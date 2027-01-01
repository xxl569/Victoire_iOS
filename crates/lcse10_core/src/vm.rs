//! LC-ScriptEngine ver1.0 确定性字节码协程虚拟机（19 Opcode + 95 Syscall）
//!
//! 严格还原《機動娼艦ヴィクトワール》ver1.0 实证语义：
//! - 19 个栈式 Opcode（含 `0x09 JNZ` / `0x0A JZ` 的 `a1 != 0` 短路求值栈语义）；
//! - 95 个实证 Syscall（重点对齐 `SC 26` 三模转场、`SC 44` 4/5 参及 `'0'` 语音安全忽略、
//!   `SC 79` 纯数据选择支挂起态 `WaitChoice`、`SC 85` `SwitchObjectsRC()` 无损恢复主舞台、
//!   `SC 97/99` 100 格大卡片存读档桥接、`SC 106` 图层卸载释放、`SC 131/132` 9 声道 Pan、
//!   `SC 135` RClick 穿透更新主舞台对话框透明度遮罩）；
//! - 完整 RCLICK 挂起与无损恢复、子脚本压栈存读档、独立 QSave/AutoSave、履历与语音重播、
//!   一键全鉴赏解锁/重置与增量 `VmEvent` 脏事件输出。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::compositing::{RgbaImage, TextureCacheKey, TextureLruCache};
use crate::save::{
    GlobalProgress, GlobalProgressStats, SaveManager, SaveSlotKind, SaveSlotSummary,
    NORMAL_SAVE_SLOT_COUNT,
};
use crate::snx::{Necemem, OpCode, SnxScript};
use crate::text::{decode_cp932_plain, decode_script_message, trim_choice_text, LanguageMode};
use crate::vfs::Vfs;
use crate::{LcseError, Result};

/// 默认最大履历条数（防止长程阅读内存无上限增长）
pub const MAX_BACKLOG_ENTRIES: usize = 500;
/// 逻辑舞台基准分辨率（原盘 4:3）
pub const STAGE_WIDTH: u32 = 800;
pub const STAGE_HEIGHT: u32 = 600;

/// DirectSound 对数音量换算（`vol: 0..=100` → 分贝 dB；`0` 返回 `-80.0` 静音）
pub fn volume_to_db(vol: i32) -> f32 {
    if vol <= 0 {
        -80.0
    } else {
        let ratio = (vol as f32).clamp(1.0, 100.0) / 100.0;
        20.0 * ratio.log10()
    }
}

/// 虚拟机变量引用地址
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VarRef {
    Int(usize),
    Bool(usize),
    CommonInt(usize),
    ConstInt(usize),
}

/// 虚拟机操作数栈值
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Value {
    Int(i32),
    Bool(bool),
    /// 字符串池原始字节（保留未解码字节以便 `\x04` 内插按需实时解析）
    RawStr(Vec<u8>),
    Ref(VarRef),
}

/// 调用栈帧（`SC 11` 压栈、`RETURN 0x0E` 出栈）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallFrame {
    pub script_name: String,
    pub return_pc: usize,
}

/// 单个图层槽位状态（对应 `SC 16..23`, `SC 61`, `SC 106`）
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LayerSlot {
    pub image_name: Option<String>,
    /// 绑定的遮罩槽编号（`SC 23(layer, mask_slot)`，`-1` 表示无遮罩）
    pub mask_binding: Option<usize>,
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub src_x: i32,
    pub src_y: i32,
    /// `-1` 表示整图宽度
    pub src_w: i32,
    /// `-1` 表示整图高度
    pub src_h: i32,
    /// 是否随消息框隐藏（`SC 61`）联动
    pub is_message_box_layer: bool,
}

/// 单个文本窗口配置与当前文本状态（`SC 29..43`, `SC 52`, `SC 75`, `SC 128`, `SC 129`）
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TextWindow {
    pub font_name: String,
    pub font_size: i32,
    pub font_weight: i32,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub antialias: bool,
    pub bold_outline: bool,
    pub shadow: bool,
    pub text_color: [u8; 3],
    pub shadow_color: [u8; 3],
    pub shadow_offset: [i32; 2],
    pub rect: [i32; 4],
    pub clip_rect: [i32; 4],
    pub char_spacing: i32,
    pub line_spacing: i32,
    pub mode: i32,
    pub word_wrap: bool,
    pub visible: bool,
    pub backlog_enabled: bool,
    pub text_speed_ms: i32,
    pub voice_channel: Option<usize>,
    pub current_text: String,
}

/// 常驻 HUD 系统按钮定义（`SC 54..59`）
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SysButton {
    pub id: usize,
    pub dx: i32,
    pub dy: i32,
    pub sx: i32,
    pub sy: i32,
    pub w: i32,
    pub h: i32,
    pub script_name: String,
    pub mode: i32,
    pub visible: bool,
    pub enabled: bool,
    pub hover_se: Option<(i32, String)>,
    pub click_se: Option<(i32, String)>,
}

/// 可点击热区单项（`SC 68` / `SC 71`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClickableItem {
    pub index: usize,
    pub dx: i32,
    pub dy: i32,
    pub sx: i32,
    pub sy: i32,
    pub w: i32,
    pub h: i32,
    pub enabled: bool,
}

/// 可点击热区集合（标题、`RCLICK` 77 热区、`_OCM`、`_OKM`、`_OMM`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClickableMap {
    pub chip_layer: usize,
    pub hover_se: Option<(i32, String)>,
    pub click_se: Option<(i32, String)>,
    pub items: Vec<ClickableItem>,
}

/// 存读档界面上下文（`SC 97`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveLoadMenuState {
    pub text_win: usize,
    pub chip_layer: usize,
    pub is_save_mode: bool,
    pub page: usize,
    /// 当前页 20 个槽位编号（`page * 20 + 0..19`）
    pub slot_ids: Vec<usize>,
}

/// 履历单条记录
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogEntry {
    pub msg_id: usize,
    pub text: String,
    pub voice: Option<String>,
}

/// 单路音频通道状态（共 9 声道 `ch 0..8`）
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AudioChannelState {
    pub channel: usize,
    pub pack_idx: Option<usize>,
    pub is_stream: bool,
    pub playing: Option<String>,
    pub is_loop: bool,
    pub volume: i32,
    pub pan: i32,
    pub volume_ref: Option<VarRef>,
    pub pan_ref: Option<VarRef>,
}

/// 转场类型（`SC 26` 三种实证模式）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionKind {
    /// `SC_26(-1, 1)`：立即刷屏
    Instant,
    /// `SC_26(0, speed, skippable, 3)`：Crossfade 交叉淡入淡出
    Crossfade { speed: i32, skippable: bool },
    /// `SC_26(1, speed, rule_mask_slot, skippable, 4)`：规则遮罩图渐变
    RuleMask {
        speed: i32,
        rule_mask_slot: usize,
        rule_mask_name: Option<String>,
        skippable: bool,
    },
}

/// 舞台状态容器（主舞台与 `RCLICK` 各自拥有独立 `StageState`，`SC 85` 切换零污染）
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StageState {
    pub layers: Vec<LayerSlot>,
    /// 独立遮罩槽数组（`SC 19` 写入、`SC 23` 绑定、`SC 26` 规则图读取）
    pub masks: Vec<Option<String>>,
    pub text_windows: Vec<TextWindow>,
    pub sys_button_layer: Option<usize>,
    pub sys_buttons: Vec<SysButton>,
    pub clickable_map: Option<ClickableMap>,
    pub save_load_menu: Option<SaveLoadMenuState>,
    pub msgbox_hidden: bool,
    pub backlog_win: Option<usize>,
    pub backlog_layer: Option<usize>,
    pub backlog_voice_icon: Option<(usize, i32, i32, i32, i32)>,
    pub erase_msg_btn_id: Option<usize>,
    pub backlog_btn_id: Option<usize>,
    pub effect_flags: [bool; 4],
}

/// 协程确定性挂起态
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmSuspend {
    /// 正在运行，尚未遇到挂起点
    Running,
    /// `SC 14(ms)`：定时等待（Logo/警示页等，支持点击跳过）
    WaitTime { ms: u32, skippable: bool },
    /// `SC 15(ms)`：等待点击（`timeout_ms = None` 表示 `SC 15(0)` 无限等待，如 `_OCM` 连点切差分）
    WaitClick { timeout_ms: Option<u32> },
    /// `SC 44`：等待玩家阅读并翻页
    WaitMessage {
        win_id: usize,
        text: String,
        voice: Option<String>,
        msg_id: usize,
        is_read: bool,
    },
    /// `SC 79`：纯数据选择支挂起态（由表现层渲染 `≥44×44pt` 大按钮覆盖层）
    WaitChoice {
        win_id: usize,
        choices: Vec<String>,
    },
    /// `SC 68` + `SC 70`：等待热区按钮点击（标题/`RCLICK`/`_OCM`/`_OKM`/`_OMM`）
    WaitClickableMap { allow_cancel: bool },
    /// `SC 97` + `SC 99`：存读档大卡片挂起态（由表现层渲染 100 格分页 `≥44pt` 大卡片）
    WaitSaveLoad {
        is_save_mode: bool,
        page: usize,
        allow_cancel: bool,
    },
    /// `SC 77`：模态确认/提示弹窗（`dialog_type`: `0=OK`, `1=OK/Cancel`）
    WaitConfirmDialog {
        title: String,
        message: String,
        dialog_type: i32,
    },
    /// `SC 82`：履历模态界面
    WaitBacklog,
    /// `HALT`：脚本正常停机（如点击「结束游戏」，表现层应安全返回标题）
    Halted,
}

/// 增量脏事件（供 Phase 2-B Godot 表现层按 Dirty Flags 消费，彻底消灭双份状态）
#[derive(Debug, Clone, PartialEq)]
pub enum VmEvent {
    WindowTitleChanged(String),
    Transition(TransitionKind),
    LayerCleared(usize),
    StageReset,
    MessageUpdated {
        win_id: usize,
        text: String,
        voice: Option<String>,
        msg_id: usize,
        clear: bool,
    },
    AudioPlay {
        channel: usize,
        name: String,
        is_loop: bool,
        is_bgm: bool,
    },
    AudioStop {
        channel: usize,
    },
    AudioFadeOut {
        channel: usize,
        ms: u32,
    },
    AudioVolumeChanged {
        channel: usize,
        volume: i32,
        db: f32,
    },
    AudioPanChanged {
        channel: usize,
        pan: i32,
    },
    ScreenModeChanged {
        mode: i32,
    },
    HideMessageBoxChanged(bool),
    AutoModeChanged(bool),
    SkipModeChanged(bool),
    BacklogUpdated,
    SaveSlotsChanged,
    RequestExitGame,
    DiagnosticWarning(String),
}

/// 进入 `RCLICK.SNX` 时压栈保存的主舞台上下文（`SC 85` 无损恢复，`SC 95` 直接序列化此处）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RClickBackup {
    pub current_script: String,
    pub pc: usize,
    pub call_stack: Vec<CallFrame>,
    pub stage: StageState,
    pub suspend: VmSuspend,
    pub pending_out_ref: Option<VarRef>,
}

/// 可完整序列化至 JSON 存档的确定性 VM 快照（不包含文本译文依赖，天然跨语种互通）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSnapshot {
    pub current_script: String,
    pub pc: usize,
    pub call_stack: Vec<CallFrame>,
    pub int_vars: Vec<i32>,
    pub bool_vars: Vec<bool>,
    pub stage: StageState,
    pub audio_channels: Vec<AudioChannelState>,
    pub backlog: Vec<BacklogEntry>,
    pub backlog_scroll: usize,
    pub last_voice: Option<String>,
    pub transition_steps: i32,
    pub right_click_enabled: bool,
    pub suspend: VmSuspend,
    pub pending_out_ref: Option<VarRef>,
}

/// LC-ScriptEngine ver1.0 确定性虚拟机
pub struct Lcse10Vm {
    vfs: Arc<Vfs>,
    necemem: Necemem,
    script_cache: HashMap<String, Arc<SnxScript>>,
    save_manager: Option<SaveManager>,
    texture_cache: TextureLruCache,

    /// 全局持久化进度（`COM[0..888]` + `common_bool[0..30598]`）
    global: GlobalProgress,
    /// 当前语种路由（默认纯净简体中文，预留日文热切）
    language: LanguageMode,

    // 执行上下文
    current_script: String,
    pc: usize,
    call_stack: Vec<CallFrame>,
    value_stack: Vec<Value>,
    int_vars: Vec<i32>,
    bool_vars: Vec<bool>,

    // 舞台与 RCLICK 双轨上下文
    stage: StageState,
    /// `INIT.SNX` 末尾 `SC_91` 时留存的主舞台基线模板（14 图层/14 遮罩/4 文本窗/系统按钮）
    init_stage_template: Option<StageState>,
    in_rclick: bool,
    rclick_backup: Option<RClickBackup>,
    /// 履历模态独立恢复点，彻底与 `rclick_backup` 解耦，避免切后台 AutoSave 落盘 `WaitBacklog`
    backlog_return_suspend: Option<(VmSuspend, Option<VarRef>)>,
    /// 本轮步进触发 Crossfade/RuleMask 转场前的主舞台元数据快照（供纯 CPU 合成旧帧，彻底零 GPU 回读）
    transition_prev_stage: Option<StageState>,
    right_click_enabled: bool,

    // 音频、履历与阅读模式
    audio_channels: Vec<AudioChannelState>,
    sound_packs: Vec<Option<String>>,
    backlog: Vec<BacklogEntry>,
    backlog_scroll: usize,
    last_voice: Option<String>,
    auto_mode: bool,
    skip_mode: bool,
    transition_steps: i32,
    thumbnail_size: (u32, u32),
    window_title: String,
    system_ready: bool,

    // 配置引用绑定（`SC 62/63/64/74/119`）
    screen_mode_ref: Option<VarRef>,
    effect_enabled_ref: Option<VarRef>,
    instant_text_ref: Option<VarRef>,
    skip_all_ref: Option<VarRef>,
    auto_speed_ref: Option<VarRef>,

    // 挂起与事件输出
    suspend: VmSuspend,
    pending_out_ref: Option<VarRef>,
    /// 当 `_OCM` 遇到原盘 3 张废弃缺失图时标记，下一条 `SC 15(0)` 自动跳过防卡死
    skip_next_ocm_wait: bool,
    /// 从 `_OCM` 静态提取的 92 组 CG 差分映射：`(page, group_idx) -> Vec<(com_idx, lower_img_name)>`
    ocm_groups: HashMap<(usize, usize), Vec<(usize, String)>>,
    events: Vec<VmEvent>,
}

impl Lcse10Vm {
    /// 创建并初始化虚拟机（载入 `NECEMEM`，挂载可选存档目录并从 `INIT` 就绪）
    pub fn new(vfs: Arc<Vfs>, save_manager: Option<SaveManager>) -> Result<Self> {
        let necemem_raw = vfs.read_script_raw("NECEMEM")?;
        let necemem = Necemem::parse_encrypted(&necemem_raw)?;

        let mut global = match &save_manager {
            Some(mgr) => mgr.load_global()?,
            None => GlobalProgress::new_defaults(),
        };
        global.normalize(necemem.n_common_int, necemem.n_common_bool);

        let mut vm = Self {
            vfs,
            int_vars: vec![0; necemem.n_int],
            bool_vars: vec![false; necemem.n_bool],
            necemem,
            script_cache: HashMap::new(),
            save_manager,
            texture_cache: TextureLruCache::default(),
            global,
            language: LanguageMode::SimplifiedChinese,
            current_script: "INIT".to_string(),
            pc: 0,
            call_stack: Vec::new(),
            value_stack: Vec::new(),
            stage: StageState::default(),
            init_stage_template: None,
            in_rclick: false,
            rclick_backup: None,
            backlog_return_suspend: None,
            transition_prev_stage: None,
            right_click_enabled: false,
            audio_channels: Vec::new(),
            sound_packs: Vec::new(),
            backlog: Vec::new(),
            backlog_scroll: 0,
            last_voice: None,
            auto_mode: false,
            skip_mode: false,
            transition_steps: 24,
            thumbnail_size: (160, 120),
            window_title: String::new(),
            system_ready: false,
            screen_mode_ref: None,
            effect_enabled_ref: None,
            instant_text_ref: None,
            skip_all_ref: None,
            auto_speed_ref: None,
            suspend: VmSuspend::Running,
            pending_out_ref: None,
            skip_next_ocm_wait: false,
            ocm_groups: HashMap::new(),
            events: Vec::new(),
        };

        // 预加载入口脚本 INIT，并静态提取 _OCM 92 组 CG 差分表供右上角计数器使用
        vm.load_script_cached("INIT")?;
        vm.init_ocm_groups_index();
        Ok(vm)
    }

    // ==================== 外部只读状态查询 ====================

    pub fn vfs(&self) -> &Arc<Vfs> {
        &self.vfs
    }

    pub fn necemem(&self) -> &Necemem {
        &self.necemem
    }

    pub fn global(&self) -> &GlobalProgress {
        &self.global
    }

    pub fn language(&self) -> LanguageMode {
        self.language
    }

    /// 切换文本解码语种路由（预留未来双语无副作用热切）
    pub fn set_language(&mut self, mode: LanguageMode) {
        self.language = mode;
    }

    pub fn current_script(&self) -> &str {
        &self.current_script
    }

    pub fn pc(&self) -> usize {
        self.pc
    }

    pub fn call_stack(&self) -> &[CallFrame] {
        &self.call_stack
    }

    pub fn stage(&self) -> &StageState {
        &self.stage
    }

    pub fn audio_channels(&self) -> &[AudioChannelState] {
        &self.audio_channels
    }

    pub fn backlog(&self) -> &[BacklogEntry] {
        &self.backlog
    }

    pub fn backlog_scroll(&self) -> usize {
        self.backlog_scroll
    }

    pub fn suspend_state(&self) -> &VmSuspend {
        &self.suspend
    }

    pub fn is_in_rclick(&self) -> bool {
        self.in_rclick
    }

    pub fn right_click_enabled(&self) -> bool {
        self.right_click_enabled
    }

    pub fn auto_mode(&self) -> bool {
        self.auto_mode
    }

    pub fn skip_mode(&self) -> bool {
        self.skip_mode
    }

    pub fn window_title(&self) -> &str {
        &self.window_title
    }

    pub fn last_voice(&self) -> Option<&str> {
        self.last_voice.as_deref()
    }

    pub fn int_var(&self, idx: usize) -> i32 {
        self.int_vars.get(idx).copied().unwrap_or(0)
    }

    pub fn bool_var(&self, idx: usize) -> bool {
        self.bool_vars.get(idx).copied().unwrap_or(false)
    }

    pub fn common_int(&self, idx: usize) -> i32 {
        self.global.common_ints.get(idx).copied().unwrap_or(0)
    }

    pub fn common_bool(&self, idx: usize) -> bool {
        self.global.common_bools.get(idx).copied().unwrap_or(false)
    }

    pub fn thumbnail_size(&self) -> (u32, u32) {
        self.thumbnail_size
    }

    /// 消费并清空当前累积的增量脏事件
    pub fn drain_events(&mut self) -> Vec<VmEvent> {
        std::mem::take(&mut self.events)
    }

    /// 判断当前是否处于主线剧情游玩态（非标题/鉴赏/回想，允许 AutoSave 写入）
    pub fn is_in_gameplay(&self) -> bool {
        let script = if let Some(backup) = &self.rclick_backup {
            backup.current_script.as_str()
        } else {
            self.current_script.as_str()
        };
        let low = script.to_ascii_lowercase();
        let is_non_gameplay = matches!(
            low.as_str(),
            "init" | "liquid" | "chui" | "_title" | "_loadattitle" | "_ocm" | "_okm" | "_omm"
        );
        // B[17] == true 表示正在从 _OKM 播放 H 回想，不应覆写主线自动存档
        let in_recollection = self.bool_var(17);
        !is_non_gameplay && !in_recollection
    }

    /// 判断当前是否处于剧情阅读态（含主线与 H 回想剧情，用于右侧栏自动/快进/履历/重播/隐框控制）
    pub fn is_in_story_reading(&self) -> bool {
        if self.in_rclick {
            return false;
        }
        let low = self.current_script.to_ascii_lowercase();
        !matches!(
            low.as_str(),
            "init" | "liquid" | "chui" | "_title" | "_loadattitle" | "_ocm" | "_okm" | "_omm"
        )
    }

    /// 判断当前是否处于标题页之前的启动 Logo/警示页（`INIT`/`LIQUID`/`CHUI`）
    pub fn is_pre_title(&self) -> bool {
        let low = self.current_script.to_ascii_lowercase();
        matches!(low.as_str(), "init" | "liquid" | "chui")
    }

    /// 判断当前是否处于全屏原生 UI 态（标题/设置/存读档/鉴赏/回想/音乐室/履历/弹窗）
    ///
    /// 严格遵循师父红线 #6：全屏 UI 态强制自动回退 4:3 原比例居中，仅 ADV 态支持底对齐填满。
    pub fn is_fullscreen_ui_mode(&self) -> bool {
        if self.in_rclick {
            return true;
        }
        if matches!(
            self.suspend,
            VmSuspend::WaitSaveLoad { .. }
                | VmSuspend::WaitBacklog
                | VmSuspend::WaitConfirmDialog { .. }
                | VmSuspend::WaitClickableMap { .. }
        ) {
            return true;
        }
        let low = self.current_script.to_ascii_lowercase();
        matches!(
            low.as_str(),
            "init" | "liquid" | "chui" | "_title" | "_loadattitle" | "_ocm" | "_okm" | "_omm"
        )
    }

    /// 若当前处于 `_OCM` CG 鉴赏连点看差分态，返回 `(当前第几张 1-based, 本组已解锁总数)`
    pub fn current_ocm_cg_counter(&self) -> Option<(usize, usize)> {
        if !self.current_script.eq_ignore_ascii_case("_ocm") {
            return None;
        }
        if !matches!(self.suspend, VmSuspend::WaitClick { timeout_ms: None }) {
            return None;
        }
        let page = self.int_var(6).max(0) as usize;
        let group = self.int_var(2).max(0) as usize;
        let cur_img = self
            .stage
            .layers
            .get(13)
            .and_then(|s| s.image_name.as_deref())?
            .to_ascii_lowercase();
        let entries = self.ocm_groups.get(&(page, group))?;
        let unlocked: Vec<&str> = entries
            .iter()
            .filter(|(com_idx, img)| self.common_int(*com_idx) != 0 && self.vfs.has_image(img))
            .map(|(_, img)| img.as_str())
            .collect();
        let pos = unlocked.iter().position(|&img| img == cur_img)?;
        Some((pos + 1, unlocked.len()))
    }

    /// 返回 `_OCM` 静态提取的 `(总组数, 有效总差分张数)`
    pub fn ocm_catalog_counts(&self) -> (usize, usize) {
        let groups = self.ocm_groups.len();
        let valid_imgs: usize = self
            .ocm_groups
            .values()
            .map(|v| v.iter().filter(|(_, img)| self.vfs.has_image(img)).count())
            .sum();
        (groups, valid_imgs)
    }

    /// 读取音频 OGG 原始字节（通过定位读 VFS，无 `memmap2`、无子进程）
    pub fn read_audio_ogg(&self, is_bgm: bool, name: &str) -> Result<Vec<u8>> {
        if is_bgm {
            self.vfs.read_bgm_raw(name)
        } else {
            self.vfs.read_sound_raw(name)
        }
    }

    /// 获取纹理缓存可变引用（供按图层合成与切后台排空使用）
    pub fn texture_cache_mut(&mut self) -> &mut TextureLruCache {
        &mut self.texture_cache
    }

    /// 渲染合成指定图层当前有效贴图（RGB + 绑定反相灰度 Mask，经 128 MiB RGBA LRU 缓存）
    pub fn composite_layer(&mut self, layer_idx: usize) -> Result<Option<Arc<RgbaImage>>> {
        let Some(slot) = self.stage.layers.get(layer_idx) else {
            return Ok(None);
        };
        let Some(rgb_name) = slot.image_name.clone() else {
            return Ok(None);
        };
        if !self.vfs.has_image(&rgb_name) {
            return Ok(None);
        }
        let mask_name = slot
            .mask_binding
            .and_then(|m_idx| self.stage.masks.get(m_idx).cloned().flatten())
            .filter(|m| self.vfs.has_image(m));
        let img = self
            .texture_cache
            .get_or_load(&self.vfs, &rgb_name, mask_name.as_deref())?;
        Ok(Some(img))
    }

    /// 纯 CPU 软件合成指定舞台的可见图层（13 最底 -> 0 最顶），彻底零 SubViewport / 零 GPU 回读
    fn render_stage_rgba_from(
        &mut self,
        stage: &StageState,
        out_w: u32,
        out_h: u32,
    ) -> RgbaImage {
        let ow = out_w.max(1) as usize;
        let oh = out_h.max(1) as usize;
        let mut pixels = vec![0u8; ow * oh * 4];
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 255;
        }

        let mut draw_list: Vec<(i32, i32, String, Option<String>)> = Vec::new();
        for slot in stage.layers.iter().rev() {
            if !slot.visible {
                continue;
            }
            if slot.is_message_box_layer && stage.msgbox_hidden {
                continue;
            }
            let Some(rgb_name) = &slot.image_name else {
                continue;
            };
            if !self.vfs.has_image(rgb_name) {
                continue;
            }
            let mask_name = slot
                .mask_binding
                .and_then(|m_idx| stage.masks.get(m_idx).cloned().flatten())
                .filter(|m| self.vfs.has_image(m));
            draw_list.push((slot.x, slot.y, rgb_name.clone(), mask_name));
        }

        let sx_scale = 800.0f32 / (ow as f32);
        let sy_scale = 600.0f32 / (oh as f32);

        for (lx, ly, rgb_name, mask_name) in draw_list {
            let Ok(img) = self
                .texture_cache
                .get_or_load(&self.vfs, &rgb_name, mask_name.as_deref())
            else {
                continue;
            };
            let sw = img.width as i32;
            let sh = img.height as i32;
            if sw <= 0 || sh <= 0 {
                continue;
            }
            let dx0 = (((lx as f32) / sx_scale).floor() as i32).clamp(0, ow as i32) as usize;
            let dx1 = ((((lx + sw) as f32) / sx_scale).ceil() as i32).clamp(0, ow as i32) as usize;
            let dy0 = (((ly as f32) / sy_scale).floor() as i32).clamp(0, oh as i32) as usize;
            let dy1 = ((((ly + sh) as f32) / sy_scale).ceil() as i32).clamp(0, oh as i32) as usize;

            for dy in dy0..dy1 {
                let sy = (((dy as f32) + 0.5) * sy_scale - (ly as f32)).floor() as i32;
                if sy < 0 || sy >= sh {
                    continue;
                }
                let src_row = (sy as usize) * (sw as usize);
                let dst_row = dy * ow;
                for dx in dx0..dx1 {
                    let sx = (((dx as f32) + 0.5) * sx_scale - (lx as f32)).floor() as i32;
                    if sx < 0 || sx >= sw {
                        continue;
                    }
                    let si = (src_row + (sx as usize)) * 4;
                    let sa = img.pixels[si + 3] as u16;
                    if sa == 0 {
                        continue;
                    }
                    let di = (dst_row + dx) * 4;
                    if sa == 255 {
                        pixels[di] = img.pixels[si];
                        pixels[di + 1] = img.pixels[si + 1];
                        pixels[di + 2] = img.pixels[si + 2];
                        pixels[di + 3] = 255;
                    } else {
                        let inv = 255 - sa;
                        pixels[di] =
                            ((img.pixels[si] as u16 * sa + pixels[di] as u16 * inv) / 255) as u8;
                        pixels[di + 1] =
                            ((img.pixels[si + 1] as u16 * sa + pixels[di + 1] as u16 * inv) / 255)
                                as u8;
                        pixels[di + 2] =
                            ((img.pixels[si + 2] as u16 * sa + pixels[di + 2] as u16 * inv) / 255)
                                as u8;
                        pixels[di + 3] = 255;
                    }
                }
            }
        }

        RgbaImage {
            width: ow as u32,
            height: oh as u32,
            pixels,
        }
    }

    /// 渲染当前纯净剧情主舞台（若处于 RCLICK 中自动读取被挂起的主舞台）为 PNG 字节流
    pub fn render_stage_thumbnail_png(&mut self, out_w: u32, out_h: u32) -> Vec<u8> {
        let target_stage = if self.in_rclick {
            self.rclick_backup
                .as_ref()
                .map(|b| b.stage.clone())
                .unwrap_or_else(|| self.stage.clone())
        } else {
            self.stage.clone()
        };
        let img = self.render_stage_rgba_from(&target_stage, out_w, out_h);
        encode_rgba_png(&img)
    }

    /// 渲染本轮转场前的旧帧 RGBA（供 Crossfade / 5 规则图渐变 Shader 使用，零 GPU 回读）
    pub fn render_transition_prev_rgba(&mut self, out_w: u32, out_h: u32) -> Option<RgbaImage> {
        let prev = self.transition_prev_stage.clone()?;
        Some(self.render_stage_rgba_from(&prev, out_w, out_h))
    }

    /// 设置纹理 LRU 缓存字节上限（便于 iOS/PC 按目标内存红线精细调优）
    pub fn set_texture_cache_max_bytes(&mut self, max_bytes: usize) {
        self.texture_cache = TextureLruCache::new(max_bytes);
    }

    /// 切后台保活：仅保留当前舞台可见图层所引用的纹理键，立即排空其余缓存
    pub fn purge_background_textures(&mut self) -> usize {
        let mut active = HashSet::new();
        for slot in &self.stage.layers {
            if slot.visible {
                if let Some(rgb) = &slot.image_name {
                    let mask = slot
                        .mask_binding
                        .and_then(|m_idx| self.stage.masks.get(m_idx).and_then(|m| m.as_deref()));
                    active.insert(TextureCacheKey::new(rgb, mask));
                }
            }
        }
        self.texture_cache.purge_inactive(&active)
    }

    // ==================== 主循环步进 ====================

    /// 连续步进直到进入下一个确定性挂起点（或达到安全最大步数上限防死循环）
    pub fn step_until_suspend(&mut self, max_steps: usize) -> Result<&VmSuspend> {
        let pre_stage = self.stage.clone();
        let ev_start = self.events.len();
        let mut steps = 0usize;
        while self.suspend == VmSuspend::Running {
            if steps >= max_steps {
                return Err(LcseError::VmRuntime(format!(
                    "步进超过上限 {max_steps} 步（可能存在死循环: script={}, pc={}）",
                    self.current_script, self.pc
                )));
            }
            self.step_one()?;
            steps += 1;
        }
        let has_visual_trans = self.events[ev_start..].iter().any(|ev| {
            matches!(
                ev,
                VmEvent::Transition(
                    TransitionKind::Crossfade { .. } | TransitionKind::RuleMask { .. }
                )
            )
        });
        if has_visual_trans {
            self.transition_prev_stage = Some(pre_stage);
        }
        Ok(&self.suspend)
    }

    /// 执行单条字节码指令
    pub fn step_one(&mut self) -> Result<()> {
        if self.suspend != VmSuspend::Running {
            return Ok(());
        }

        let script = self.load_script_cached(&self.current_script.clone())?;
        if self.pc >= script.instructions.len() {
            // 若脚本自然执行到末尾，按 RETURN/HALT 处理
            if let Some(frame) = self.call_stack.pop() {
                self.current_script = frame.script_name;
                self.pc = frame.return_pc;
            } else {
                self.suspend = VmSuspend::Halted;
            }
            return Ok(());
        }

        let inst = script.instructions[self.pc];
        self.pc += 1;

        match inst.op {
            OpCode::Halt => {
                self.value_stack.clear();
                self.suspend = VmSuspend::Halted;
                self.events.push(VmEvent::RequestExitGame);
            }
            OpCode::Line => {}
            OpCode::Pop => {
                self.value_stack.pop();
            }
            OpCode::PushImm => {
                let val = match inst.a1 {
                    0 => Value::Int(inst.a2 as i32),
                    1 => Value::Bool(inst.a2 != 0),
                    2 => Value::RawStr(script.get_raw_string(inst.a2)?.to_vec()),
                    other => {
                        return Err(LcseError::VmRuntime(format!(
                            "未知立即数类型 a1={other} (script={}, pc={})",
                            self.current_script,
                            self.pc - 1
                        )));
                    }
                };
                self.value_stack.push(val);
            }
            OpCode::PushVar => {
                let var_ref = self.resolve_var_ref(inst.a1 as usize, inst.a2)?;
                let val = self.read_var_value(var_ref);
                self.value_stack.push(val);
            }
            OpCode::PushRef => {
                let var_ref = self.resolve_var_ref(inst.a1 as usize, inst.a2)?;
                self.value_stack.push(Value::Ref(var_ref));
            }
            OpCode::Add | OpCode::Sub | OpCode::Mul | OpCode::Div | OpCode::Mod => {
                let r = self.pop_int()?;
                let l = self.pop_int()?;
                let res = match inst.op {
                    OpCode::Add => l.wrapping_add(r),
                    OpCode::Sub => l.wrapping_sub(r),
                    OpCode::Mul => l.wrapping_mul(r),
                    OpCode::Div => {
                        if r == 0 {
                            0
                        } else {
                            l.wrapping_div(r)
                        }
                    }
                    OpCode::Mod => {
                        if r == 0 {
                            0
                        } else {
                            l.wrapping_rem(r)
                        }
                    }
                    _ => unreachable!(),
                };
                self.value_stack.push(Value::Int(res));
            }
            OpCode::Neg => {
                let x = self.pop_int()?;
                self.value_stack.push(Value::Int(x.wrapping_neg()));
            }
            OpCode::Cmp => {
                let r = self.pop_int()?;
                let l = self.pop_int()?;
                let res = match inst.a1 {
                    0 => l == r,
                    1 => l != r,
                    2 => l < r,
                    3 => l <= r,
                    4 => l > r,
                    5 => l >= r,
                    other => {
                        return Err(LcseError::VmRuntime(format!("未知比较符 a1={other}")));
                    }
                };
                self.value_stack.push(Value::Bool(res));
            }
            OpCode::Jmp => {
                self.pc = inst.a2 as usize;
                self.value_stack.clear();
            }
            OpCode::Jnz => {
                let cond = self.pop_bool()?;
                if cond {
                    // 短路 `||`：a1 != 0 时保留 true 在栈顶并跳至目标
                    if inst.a1 != 0 {
                        self.value_stack.push(Value::Bool(true));
                    }
                    self.pc = inst.a2 as usize;
                }
            }
            OpCode::Jz => {
                let cond = self.pop_bool()?;
                if !cond {
                    // 短路 `&&`：a1 != 0 时保留 false 在栈顶并跳至目标
                    if inst.a1 != 0 {
                        self.value_stack.push(Value::Bool(false));
                    }
                    self.pc = inst.a2 as usize;
                }
            }
            OpCode::Assign => {
                let rhs = self
                    .value_stack
                    .pop()
                    .ok_or_else(|| LcseError::VmRuntime("Assign 缺少右值".into()))?;
                let lhs = self
                    .value_stack
                    .pop()
                    .ok_or_else(|| LcseError::VmRuntime("Assign 缺少左值引用".into()))?;
                let Value::Ref(var_ref) = lhs else {
                    return Err(LcseError::VmRuntime(format!(
                        "Assign 左值不是变量引用: {:?}",
                        lhs
                    )));
                };
                self.write_var_value(var_ref, &rhs);
                self.value_stack.push(rhs);
            }
            OpCode::Inc => {
                let lhs = self
                    .value_stack
                    .pop()
                    .ok_or_else(|| LcseError::VmRuntime("Inc 缺少操作数".into()))?;
                let Value::Ref(var_ref) = lhs else {
                    return Err(LcseError::VmRuntime("Inc 操作数不是变量引用".into()));
                };
                let next = self.read_var_int(var_ref).wrapping_add(1);
                self.write_var_int(var_ref, next);
                self.value_stack.push(Value::Int(next));
            }
            OpCode::Dec => {
                let lhs = self
                    .value_stack
                    .pop()
                    .ok_or_else(|| LcseError::VmRuntime("Dec 缺少操作数".into()))?;
                let Value::Ref(var_ref) = lhs else {
                    return Err(LcseError::VmRuntime("Dec 操作数不是变量引用".into()));
                };
                let next = self.read_var_int(var_ref).wrapping_sub(1);
                self.write_var_int(var_ref, next);
                self.value_stack.push(Value::Int(next));
            }
            OpCode::Return => {
                self.value_stack.clear();
                if let Some(frame) = self.call_stack.pop() {
                    self.current_script = frame.script_name;
                    self.pc = frame.return_pc;
                    // 父脚本中 SC_11 之后紧跟 POP (0x0C)，归还子脚本返回值占位
                    self.value_stack.push(Value::Int(0));
                } else if self.in_rclick {
                    // 兜底：若 RCLICK 返回到空栈，恢复主舞台
                    self.restore_from_rclick();
                } else {
                    self.suspend = VmSuspend::Halted;
                }
            }
            OpCode::Syscall => {
                let args = std::mem::take(&mut self.value_stack);
                let prev_script = self.current_script.clone();
                let prev_pc = self.pc;
                self.dispatch_syscall(inst.a1, &args)?;
                // 仅当控制流未发生脚本跳转/读档/RClick切换时，才向当前脚本压入 Syscall 返回值占位
                let switched_flow = matches!(inst.a1, 10 | 11 | 85 | 92 | 96)
                    || self.current_script != prev_script
                    || self.pc != prev_pc;
                if !switched_flow {
                    self.value_stack.push(Value::Int(0));
                }
            }
        }

        Ok(())
    }

    // ==================== 玩家交互驱动接口 ====================

    /// 点击推进（用于 `WaitTime` 跳过、`WaitClick`、`WaitMessage` 翻页；在 Auto/Skip 态自动停止）
    pub fn advance_click(&mut self) -> Result<()> {
        if self.auto_mode {
            self.set_auto_mode(false);
        }
        if self.skip_mode {
            self.set_skip_mode(false);
        }
        match &self.suspend {
            VmSuspend::WaitTime { .. } | VmSuspend::WaitClick { .. } => {
                self.suspend = VmSuspend::Running;
                Ok(())
            }
            VmSuspend::WaitMessage { msg_id, .. } => {
                let id = *msg_id;
                if let Some(slot) = self.global.common_bools.get_mut(id) {
                    *slot = true;
                }
                self.suspend = VmSuspend::Running;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// 供 Auto/Skip 定时器触发推进（不取消 Auto/Skip 模式本身）
    pub fn advance_automated(&mut self) -> Result<bool> {
        match &self.suspend {
            VmSuspend::WaitTime { .. } | VmSuspend::WaitClick { .. } => {
                self.suspend = VmSuspend::Running;
                Ok(true)
            }
            VmSuspend::WaitMessage {
                msg_id, is_read, ..
            } => {
                // Skip 仅已读模式下，遇到未读句自动停止 Skip
                if self.skip_mode && self.common_int(4) == 0 && !*is_read {
                    self.set_skip_mode(false);
                    return Ok(false);
                }
                let id = *msg_id;
                if let Some(slot) = self.global.common_bools.get_mut(id) {
                    *slot = true;
                }
                self.suspend = VmSuspend::Running;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// 响应 `SC 79` 文本选择支（`choice_idx: 0..choices.len()`）
    pub fn choose(&mut self, choice_idx: usize) -> Result<()> {
        let VmSuspend::WaitChoice { choices, .. } = &self.suspend else {
            return Err(LcseError::VmRuntime("当前不处于选择支挂起态".into()));
        };
        if choice_idx >= choices.len() {
            return Err(LcseError::VmRuntime(format!(
                "选择支索引越界: {choice_idx} (总数={})",
                choices.len()
            )));
        }
        if let Some(out_ref) = self.pending_out_ref.take() {
            self.write_var_int(out_ref, choice_idx as i32);
        }
        self.suspend = VmSuspend::Running;
        Ok(())
    }

    /// 点击热区第 `item_idx` 个按钮（用于 `WaitClickableMap`：标题、`RCLICK`、`_OCM`、`_OKM`、`_OMM`）
    pub fn click_map_item(&mut self, item_idx: usize) -> Result<()> {
        let VmSuspend::WaitClickableMap { .. } = self.suspend else {
            return Err(LcseError::VmRuntime("当前不处于热区等待态".into()));
        };
        let enabled = self
            .stage
            .clickable_map
            .as_ref()
            .and_then(|m| m.items.get(item_idx))
            .map(|it| it.enabled)
            .unwrap_or(false);
        if !enabled {
            return Err(LcseError::VmRuntime(format!(
                "热区按钮 {item_idx} 未启用或不存在"
            )));
        }
        if let Some(out_ref) = self.pending_out_ref.take() {
            self.write_var_int(out_ref, item_idx as i32);
        }
        self.suspend = VmSuspend::Running;
        Ok(())
    }

    /// 按逻辑坐标 `(x, y)`（`800×600`）命中热区并触发点击，返回命中的热区索引
    pub fn click_map_at(&mut self, x: i32, y: i32) -> Result<Option<usize>> {
        let hit = self.hit_test_clickable_map(x, y);
        if let Some(idx) = hit {
            self.click_map_item(idx)?;
        }
        Ok(hit)
    }

    /// 查询逻辑坐标 `(x, y)` 命中的启用热区索引
    pub fn hit_test_clickable_map(&self, x: i32, y: i32) -> Option<usize> {
        let map = self.stage.clickable_map.as_ref()?;
        for item in &map.items {
            if item.enabled
                && x >= item.dx
                && x < item.dx + item.w
                && y >= item.dy
                && y < item.dy + item.h
            {
                return Some(item.index);
            }
        }
        None
    }

    /// 右键/取消当前可点击热区（如在 `RCLICK` 按双指/返回退出菜单）
    pub fn cancel_clickable_map(&mut self) -> Result<()> {
        match self.suspend {
            VmSuspend::WaitClickableMap { allow_cancel: true }
            | VmSuspend::WaitSaveLoad {
                allow_cancel: true, ..
            } => {
                if let Some(out_ref) = self.pending_out_ref.take() {
                    self.write_var_int(out_ref, -1);
                }
                self.suspend = VmSuspend::Running;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// 响应 `SC 99` 存读档界面选择（`0..19` 当前页槽位、`20` 下一页、`21` 上一页、`22` 返回、`-1` 取消）
    pub fn save_load_select(&mut self, action_idx: i32) -> Result<()> {
        let VmSuspend::WaitSaveLoad { .. } = self.suspend else {
            return Err(LcseError::VmRuntime("当前不处于存读档挂起态".into()));
        };
        if let Some(out_ref) = self.pending_out_ref.take() {
            self.write_var_int(out_ref, action_idx);
        }
        self.suspend = VmSuspend::Running;
        Ok(())
    }

    /// 响应 `SC 77` 确认弹窗（`confirmed = true` 写 `1`，`false` 写 `0`）
    pub fn respond_confirm(&mut self, confirmed: bool) -> Result<()> {
        let VmSuspend::WaitConfirmDialog { .. } = self.suspend else {
            return Err(LcseError::VmRuntime("当前不处于确认弹窗挂起态".into()));
        };
        if let Some(out_ref) = self.pending_out_ref.take() {
            self.write_var_int(out_ref, if confirmed { 1 } else { 0 });
        }
        self.suspend = VmSuspend::Running;
        Ok(())
    }

    /// 呼出右键系统设置菜单（挂起当前主舞台上下文并切入 `RCLICK.SNX`）
    pub fn open_rclick_menu(&mut self) -> Result<bool> {
        if self.in_rclick || !self.right_click_enabled {
            return Ok(false);
        }
        // 进入设置菜单前关闭 Auto/Skip
        self.set_auto_mode(false);
        self.set_skip_mode(false);

        self.rclick_backup = Some(RClickBackup {
            current_script: self.current_script.clone(),
            pc: self.pc,
            call_stack: self.call_stack.clone(),
            stage: self.stage.clone(),
            suspend: self.suspend.clone(),
            pending_out_ref: self.pending_out_ref,
        });

        self.in_rclick = true;
        self.stage = StageState::default();
        self.call_stack.clear();
        self.value_stack.clear();
        self.current_script = "RCLICK".to_string();
        self.pc = 0;
        self.suspend = VmSuspend::Running;
        self.pending_out_ref = None;
        Ok(true)
    }

    /// 触发常驻 HUD 系统按钮（`0=隐框`, `1=快进`, `2=履历`, `3=自动`, `4=重播语音`, `5=履历上页`, `6=履历下页`）
    pub fn trigger_sys_button(&mut self, btn_id: usize) -> Result<bool> {
        let Some(btn) = self.stage.sys_buttons.get(btn_id).cloned() else {
            return Ok(false);
        };
        if !btn.enabled || btn.script_name.is_empty() {
            return Ok(false);
        }
        // 压入当前挂起点前的位置执行按钮子脚本（如 `_SB_BackLogMode`, `_SB_ReplayVoice`）
        let script_name = btn.script_name;
        match script_name.to_ascii_lowercase().as_str() {
            "_sb_erasemsgbutton" => {
                self.toggle_hide_msgbox();
                Ok(true)
            }
            "_sb_automode" => {
                self.toggle_auto_mode();
                Ok(true)
            }
            "_sb_skipbutton" => {
                self.toggle_skip_mode();
                Ok(true)
            }
            "_sb_replayvoice" => {
                self.replay_last_voice();
                Ok(true)
            }
            "_sb_backlogmode" => {
                self.enter_backlog_modal();
                Ok(true)
            }
            "_sb_backlogprev" => {
                self.backlog_scroll_prev();
                Ok(true)
            }
            "_sb_backlognext" => {
                self.backlog_scroll_next();
                Ok(true)
            }
            _ => {
                // 通用回退：真正执行该子脚本
                self.call_stack.push(CallFrame {
                    script_name: self.current_script.clone(),
                    return_pc: self.pc,
                });
                self.current_script = script_name;
                self.pc = 0;
                self.suspend = VmSuspend::Running;
                Ok(true)
            }
        }
    }

    /// 切换隐藏消息框
    pub fn toggle_hide_msgbox(&mut self) {
        self.stage.msgbox_hidden = !self.stage.msgbox_hidden;
        self.events
            .push(VmEvent::HideMessageBoxChanged(self.stage.msgbox_hidden));
    }

    /// 切换自动播放模式
    pub fn toggle_auto_mode(&mut self) {
        let next = !self.auto_mode;
        self.set_auto_mode(next);
    }

    pub fn set_auto_mode(&mut self, enabled: bool) {
        if self.auto_mode != enabled {
            self.auto_mode = enabled;
            if enabled {
                self.set_skip_mode(false);
            }
            self.events.push(VmEvent::AutoModeChanged(enabled));
        }
    }

    /// 切换快进模式
    pub fn toggle_skip_mode(&mut self) {
        let next = !self.skip_mode;
        self.set_skip_mode(next);
    }

    pub fn set_skip_mode(&mut self, enabled: bool) {
        if self.skip_mode != enabled {
            self.skip_mode = enabled;
            if enabled {
                self.set_auto_mode(false);
            }
            self.events.push(VmEvent::SkipModeChanged(enabled));
        }
    }

    /// 进入履历模态界面（支持移动端上滑直接呼出；与 `rclick_backup` 物理隔离）
    pub fn enter_backlog_modal(&mut self) {
        if self.suspend == VmSuspend::WaitBacklog {
            return;
        }
        self.set_auto_mode(false);
        self.set_skip_mode(false);
        self.backlog_scroll = self.backlog.len().saturating_sub(1);
        if self.suspend != VmSuspend::Running {
            self.backlog_return_suspend = Some((self.suspend.clone(), self.pending_out_ref));
        } else {
            self.backlog_return_suspend = None;
        }
        self.suspend = VmSuspend::WaitBacklog;
        self.events.push(VmEvent::BacklogUpdated);
    }

    /// 退出履历模态界面，无损恢复原阅读态
    pub fn close_backlog(&mut self) {
        if self.suspend != VmSuspend::WaitBacklog {
            return;
        }
        if let Some((prev_suspend, prev_out_ref)) = self.backlog_return_suspend.take() {
            self.suspend = prev_suspend;
            self.pending_out_ref = prev_out_ref;
        } else {
            self.suspend = VmSuspend::Running;
        }
        self.events.push(VmEvent::BacklogUpdated);
    }

    /// 履历上滚一条
    pub fn backlog_scroll_prev(&mut self) {
        self.backlog_scroll = self.backlog_scroll.saturating_sub(1);
        self.events.push(VmEvent::BacklogUpdated);
    }

    /// 履历下滚一条
    pub fn backlog_scroll_next(&mut self) {
        if self.backlog_scroll + 1 < self.backlog.len() {
            self.backlog_scroll += 1;
            self.events.push(VmEvent::BacklogUpdated);
        }
    }

    /// 重播当前/上一句主消息窗语音（`SC 112`）
    pub fn replay_last_voice(&mut self) -> bool {
        let Some(voice) = self.last_voice.clone() else {
            return false;
        };
        self.play_voice_internal(&voice)
    }

    /// 重播履历第 `index` 条历史语音
    pub fn replay_backlog_voice(&mut self, index: usize) -> bool {
        let Some(voice) = self.backlog.get(index).and_then(|e| e.voice.clone()) else {
            return false;
        };
        self.play_voice_internal(&voice)
    }

    /// 安全返回标题（用于移动端「结束游戏」按钮与 `SC 92`，绝不 `exit(0)`）
    pub fn return_to_title_safe(&mut self) -> Result<()> {
        // 返回标题前若处于主线剧情态，自动保活写入 AutoSave
        if self.is_in_gameplay() {
            let _ = self.auto_save(None);
        }

        // 保留用户在 RCLICK 中通过 SC_135 调整过的最新对话框透明度遮罩 (masks[1])
        let latest_msg_mask = self
            .rclick_backup
            .as_ref()
            .and_then(|b| b.stage.masks.get(1).cloned().flatten())
            .or_else(|| self.stage.masks.get(1).cloned().flatten());

        self.in_rclick = false;
        self.backlog_return_suspend = None;
        self.transition_prev_stage = None;
        self.skip_next_ocm_wait = false;
        self.set_auto_mode(false);
        self.set_skip_mode(false);
        self.stop_all_audio();
        self.call_stack.clear();
        self.value_stack.clear();
        self.pending_out_ref = None;
        self.backlog.clear();
        self.backlog_scroll = 0;
        self.last_voice = None;

        // 必须从 INIT.SNX 留存的主舞台基线（或 rclick_backup）恢复完整 14 层/4 文本窗/遮罩/系统按钮，
        // 彻底杜绝 RCLICK 残缺 2 层舞台（含 layer 1 = bg_black）污染后续新游戏导致黑屏无字！
        let backup = self.rclick_backup.take();
        if let Some(tpl) = &self.init_stage_template {
            self.stage = tpl.clone();
        } else if let Some(b) = backup {
            self.stage = b.stage;
        }
        if let Some(mask_name) = latest_msg_mask {
            self.ensure_mask_len(2);
            self.stage.masks[1] = Some(mask_name);
        }

        self.stage.clickable_map = None;
        self.stage.save_load_menu = None;
        self.stage.msgbox_hidden = false;
        // 隐藏所有图层并清空动态剧情槽位（保留 layer 0/1/3 等 INIT 常驻系统 UI 槽位与遮罩绑定）
        for (i, slot) in self.stage.layers.iter_mut().enumerate() {
            slot.visible = false;
            if i >= 5 {
                slot.image_name = None;
            }
        }
        for tw in &mut self.stage.text_windows {
            tw.current_text.clear();
        }
        for btn in &mut self.stage.sys_buttons {
            btn.visible = false;
            btn.enabled = false;
        }

        // 清零周目局部脚本变量（防 B[17] 回想标志与前周目路线旗标污染新游戏）
        self.int_vars.fill(0);
        self.bool_vars.fill(false);
        self.right_click_enabled = true;

        self.purge_background_textures();
        self.current_script = "_TITLE".to_string();
        self.pc = 0;
        self.suspend = VmSuspend::Running;
        self.events.push(VmEvent::StageReset);
        self.persist_global_best_effort();
        Ok(())
    }

    // ==================== 存读档、QSave、AutoSave 与全解锁 ====================

    /// 构造当前主舞台的确定性快照（若处于 `RCLICK` 中，自动抓取被挂起的主舞台而非设置页！）
    pub fn capture_snapshot(&self) -> VmSnapshot {
        if self.in_rclick {
            if let Some(backup) = &self.rclick_backup {
                return VmSnapshot {
                    current_script: backup.current_script.clone(),
                    pc: backup.pc,
                    call_stack: backup.call_stack.clone(),
                    int_vars: self.int_vars.clone(),
                    bool_vars: self.bool_vars.clone(),
                    stage: backup.stage.clone(),
                    audio_channels: self.audio_channels.clone(),
                    backlog: self.backlog.clone(),
                    backlog_scroll: self.backlog_scroll,
                    last_voice: self.last_voice.clone(),
                    transition_steps: self.transition_steps,
                    right_click_enabled: true,
                    suspend: backup.suspend.clone(),
                    pending_out_ref: backup.pending_out_ref,
                };
            }
        }
        // 若处于履历模态（如履历期间切后台触发 AutoSave），序列化底层原始挂起态而非 WaitBacklog
        let (eff_suspend, eff_out_ref) = if self.suspend == VmSuspend::WaitBacklog {
            if let Some((s, out)) = &self.backlog_return_suspend {
                (s.clone(), *out)
            } else {
                (VmSuspend::Running, self.pending_out_ref)
            }
        } else {
            (self.suspend.clone(), self.pending_out_ref)
        };
        VmSnapshot {
            current_script: self.current_script.clone(),
            pc: self.pc,
            call_stack: self.call_stack.clone(),
            int_vars: self.int_vars.clone(),
            bool_vars: self.bool_vars.clone(),
            stage: self.stage.clone(),
            audio_channels: self.audio_channels.clone(),
            backlog: self.backlog.clone(),
            backlog_scroll: self.backlog_scroll,
            last_voice: self.last_voice.clone(),
            transition_steps: self.transition_steps,
            right_click_enabled: self.right_click_enabled,
            suspend: eff_suspend,
            pending_out_ref: eff_out_ref,
        }
    }

    /// 从快照无损恢复完整虚拟机状态（含调用栈、图层、音频、Pan 复位与履历）
    pub fn restore_snapshot(&mut self, snap: VmSnapshot) -> Result<()> {
        self.in_rclick = false;
        self.rclick_backup = None;
        self.backlog_return_suspend = None;
        self.transition_prev_stage = None;
        self.skip_next_ocm_wait = false;
        self.set_auto_mode(false);
        self.set_skip_mode(false);
        self.stop_all_audio();

        self.current_script = snap.current_script;
        self.pc = snap.pc;
        self.call_stack = snap.call_stack;
        self.value_stack.clear();
        self.int_vars = snap.int_vars;
        self.bool_vars = snap.bool_vars;
        self.stage = snap.stage;
        self.backlog = snap.backlog;
        self.backlog_scroll = snap.backlog_scroll;
        self.last_voice = snap.last_voice;
        self.transition_steps = snap.transition_steps;
        self.right_click_enabled = snap.right_click_enabled;
        // 兼容旧存档：若曾误落盘 WaitBacklog，安全回退 Running 防关闭履历僵死
        self.suspend = if snap.suspend == VmSuspend::WaitBacklog {
            VmSuspend::Running
        } else {
            snap.suspend
        };
        self.pending_out_ref = snap.pending_out_ref;

        // 旧版黑屏坏档自动自愈：若读入的旧存档存在 RCLICK 污染（layer 1 为 bg_black 或缺失 text_windows/masks），
        // 自动用 INIT 主舞台模板修复基础设施，防止覆盖安装后读旧档复现纯黑屏！
        let layer1_broken = self
            .stage
            .layers
            .get(1)
            .and_then(|l| l.image_name.as_deref())
            .map(|n| n.eq_ignore_ascii_case("bg_black"))
            .unwrap_or(true);
        let text_win_broken =
            self.stage.text_windows.is_empty() || !self.stage.text_windows[0].visible;
        if let Some(tpl) = self.init_stage_template.clone() {
            if self.stage.layers.len() < tpl.layers.len() || layer1_broken {
                if self.stage.layers.len() < tpl.layers.len() {
                    self.stage.layers.resize(tpl.layers.len(), LayerSlot::default());
                }
                for fixed_idx in [0usize, 1, 3] {
                    if let Some(tpl_slot) = tpl.layers.get(fixed_idx) {
                        let was_vis = self.stage.layers[fixed_idx].visible;
                        self.stage.layers[fixed_idx] = tpl_slot.clone();
                        self.stage.layers[fixed_idx].visible = if fixed_idx == 1 {
                            was_vis || matches!(self.suspend, VmSuspend::WaitMessage { .. })
                        } else {
                            was_vis
                        };
                    }
                }
                for char_idx in 5..=11 {
                    if self.stage.layers[char_idx].mask_binding.is_none() {
                        self.stage.layers[char_idx].mask_binding =
                            tpl.layers.get(char_idx).and_then(|s| s.mask_binding);
                    }
                }
            }
            if self.stage.masks.len() < tpl.masks.len() {
                let old_masks = self.stage.masks.clone();
                self.stage.masks = tpl.masks.clone();
                for (i, m) in old_masks.into_iter().enumerate() {
                    if m.is_some() && i < self.stage.masks.len() {
                        self.stage.masks[i] = m;
                    }
                }
            }
            if text_win_broken && !tpl.text_windows.is_empty() {
                let prev_text = self
                    .stage
                    .text_windows
                    .first()
                    .map(|tw| tw.current_text.clone())
                    .unwrap_or_default();
                self.stage.text_windows = tpl.text_windows.clone();
                if let Some(tw0) = self.stage.text_windows.first_mut() {
                    if !prev_text.is_empty() {
                        tw0.current_text = prev_text;
                    }
                    tw0.visible = true;
                    tw0.backlog_enabled = true;
                }
            }
            if self.stage.sys_buttons.is_empty() && !tpl.sys_buttons.is_empty() {
                self.stage.sys_buttons = tpl.sys_buttons.clone();
                if matches!(self.suspend, VmSuspend::WaitMessage { .. }) {
                    for btn in self.stage.sys_buttons.iter_mut().take(5) {
                        btn.visible = true;
                        btn.enabled = true;
                    }
                }
            }
        }

        // 恢复音频通道与 Pan，同时保持当前全局设置音量（不让旧存档过期音量覆盖最新设置）
        let mut restored_channels = snap.audio_channels;
        for ch in &mut restored_channels {
            if let Some(vref) = ch.volume_ref {
                ch.volume = self.read_var_int(vref);
            }
        }
        self.audio_channels = restored_channels;
        for ch in &self.audio_channels {
            self.events.push(VmEvent::AudioPanChanged {
                channel: ch.channel,
                pan: ch.pan,
            });
            self.events.push(VmEvent::AudioVolumeChanged {
                channel: ch.channel,
                volume: ch.volume,
                db: volume_to_db(ch.volume),
            });
            if let Some(name) = &ch.playing {
                if ch.is_loop {
                    self.events.push(VmEvent::AudioPlay {
                        channel: ch.channel,
                        name: name.clone(),
                        is_loop: true,
                        is_bgm: ch.channel == 0,
                    });
                }
            }
        }

        // 通知桥接层全量重同步图层并清除残留转场
        self.events.push(VmEvent::StageReset);
        self.events.push(VmEvent::Transition(TransitionKind::Instant));
        if let Some(win0) = self.stage.text_windows.first() {
            self.events.push(VmEvent::MessageUpdated {
                win_id: 0,
                text: win0.current_text.clone(),
                voice: None,
                msg_id: 0,
                clear: true,
            });
        }
        Ok(())
    }

    /// 直接保存到指定槽位（常规 `0..99` / `Quick` / `Auto`）
    pub fn save_to_slot(
        &mut self,
        kind: SaveSlotKind,
        thumbnail_png_bytes: Option<Vec<u8>>,
    ) -> Result<SaveSlotSummary> {
        let mgr = self
            .save_manager
            .clone()
            .ok_or_else(|| LcseError::SaveError("未挂载存档目录".into()))?;
        let thumb_bytes = match thumbnail_png_bytes {
            Some(b) if !b.is_empty() => Some(b),
            _ => {
                let (tw, th) = self.thumbnail_size;
                let png = self.render_stage_thumbnail_png(tw.max(160), th.max(120));
                if png.is_empty() { None } else { Some(png) }
            }
        };
        let snap = self.capture_snapshot();
        let summary_text = self.current_summary_text(&snap);
        let script_name = snap.current_script.clone();
        let summary = mgr.save_slot(kind, script_name, summary_text, thumb_bytes, snap)?;
        mgr.save_global(&self.global)?;
        self.events.push(VmEvent::SaveSlotsChanged);
        Ok(summary)
    }

    /// 直接读取指定槽位并无损恢复
    pub fn load_from_slot(&mut self, kind: SaveSlotKind) -> Result<()> {
        let mgr = self
            .save_manager
            .clone()
            .ok_or_else(|| LcseError::SaveError("未挂载存档目录".into()))?;
        let file = mgr.load_slot::<VmSnapshot>(kind)?;
        self.restore_snapshot(file.snapshot)
    }

    /// 移动端侧栏一键快存（独立 `qsave.json`，物理隔离于 0..99）
    pub fn quick_save(&mut self, thumbnail_png_bytes: Option<Vec<u8>>) -> Result<SaveSlotSummary> {
        if !self.is_in_gameplay() {
            return Err(LcseError::SaveError("仅剧情游玩态支持快存".into()));
        }
        self.save_to_slot(SaveSlotKind::Quick, thumbnail_png_bytes)
    }

    /// 移动端侧栏一键快读
    pub fn quick_load(&mut self) -> Result<()> {
        self.load_from_slot(SaveSlotKind::Quick)
    }

    /// 切后台/返回标题自动保活存档（标题页与鉴赏页严格守卫禁止覆写剧情自动存档！）
    pub fn auto_save(
        &mut self,
        thumbnail_png_bytes: Option<Vec<u8>>,
    ) -> Result<Option<SaveSlotSummary>> {
        if !self.is_in_gameplay() {
            return Ok(None);
        }
        let summary = self.save_to_slot(SaveSlotKind::Auto, thumbnail_png_bytes)?;
        Ok(Some(summary))
    }

    /// 读取自动保活存档
    pub fn load_auto_save(&mut self) -> Result<()> {
        self.load_from_slot(SaveSlotKind::Auto)
    }

    /// 列出全部 100 格常规存档摘要（供 Godot 分页大卡片展示）
    pub fn list_save_slots(&self) -> Vec<SaveSlotSummary> {
        match &self.save_manager {
            Some(mgr) => mgr.list_normal_summaries(),
            None => (0..NORMAL_SAVE_SLOT_COUNT)
                .map(|i| SaveSlotSummary {
                    kind: SaveSlotKind::Normal(i),
                    exists: false,
                    timestamp_unix: 0,
                    script_name: String::new(),
                    summary_text: String::new(),
                    thumbnail_png_bytes: None,
                })
                .collect(),
        }
    }

    /// 一键全鉴赏解锁（含通关标志 `COM[26]` + 全 CG + 63 个 H 回想）并原子落盘
    pub fn unlock_all_gallery(&mut self) -> Result<GlobalProgressStats> {
        self.global.unlock_all_gallery();
        if let Some(mgr) = &self.save_manager {
            mgr.save_global(&self.global)?;
        }
        Ok(self.global.stats())
    }

    /// 一键重置鉴赏与已读进度（保留系统设置，绝不影响手动存档）并原子落盘
    pub fn reset_gallery_and_read(&mut self) -> Result<GlobalProgressStats> {
        self.global.reset_gallery_and_read();
        if let Some(mgr) = &self.save_manager {
            mgr.save_global(&self.global)?;
        }
        Ok(self.global.stats())
    }

    /// 返回当前全局鉴赏与已读统计
    pub fn gallery_stats(&self) -> GlobalProgressStats {
        self.global.stats()
    }

    // ==================== 95 个 Syscall 完整分发表 ====================

    fn dispatch_syscall(&mut self, sc_id: u32, args: &[Value]) -> Result<()> {
        match sc_id {
            // ---------- 脚本与流程控制 ----------
            10 => {
                // SC_10(script_name): JumpScript（清调用栈切换脚本）
                let name = self.arg_string_plain(args, 0)?;
                self.call_stack.clear();
                self.current_script = name;
                self.pc = 0;
            }
            11 => {
                // SC_11(script_name): CallScript（压栈调用子脚本）
                let name = self.arg_string_plain(args, 0)?;
                self.call_stack.push(CallFrame {
                    script_name: self.current_script.clone(),
                    return_pc: self.pc,
                });
                self.current_script = name;
                self.pc = 0;
            }
            12 => {
                // SC_12(title): SetWindowTitle
                let title = self.arg_string_decoded(args, 0)?;
                self.window_title = title.clone();
                self.events.push(VmEvent::WindowTitleChanged(title));
            }
            13 => {
                // SC_13(): ResetTimer（确定性状态机中无需真实墙钟）
            }
            14 => {
                // SC_14(ms): Wait（Logo/警示页支持点击跳过）
                let ms = self.arg_int(args, 0).max(0) as u32;
                if ms > 0 {
                    self.suspend = VmSuspend::WaitTime {
                        ms,
                        skippable: true,
                    };
                }
            }
            15 => {
                // SC_15(ms): WaitClickOrTime（ms == 0 无限等待点击，如 _OCM 差分连点）
                let ms = self.arg_int(args, 0);
                if self.skip_next_ocm_wait && ms == 0 {
                    // 原盘 _OCM 废弃缺失差分图，跳过无图空等
                    self.skip_next_ocm_wait = false;
                } else {
                    self.suspend = VmSuspend::WaitClick {
                        timeout_ms: if ms > 0 { Some(ms as u32) } else { None },
                    };
                }
            }

            // ---------- 图层与渲染 ----------
            16 => {
                // SC_16(count): AllocLayers
                let count = self.arg_int(args, 0).max(0) as usize;
                self.stage.layers = vec![LayerSlot::default(); count];
            }
            17 => {
                // SC_17(count): AllocMasks
                let count = self.arg_int(args, 0).max(0) as usize;
                self.stage.masks = vec![None; count];
            }
            18 => {
                // SC_18(layer, image_name): LoadImage
                let layer = self.arg_int(args, 0).max(0) as usize;
                let img_name = self.arg_string_plain(args, 1)?;
                self.ensure_layer_len(layer + 1);
                if !self.vfs.has_image(&img_name) {
                    if self.current_script.eq_ignore_ascii_case("_OCM") {
                        self.skip_next_ocm_wait = true;
                    }
                    self.events.push(VmEvent::DiagnosticWarning(format!(
                        "SC_18 图像缺失已安全忽略: script={}, layer={layer}, image={img_name}",
                        self.current_script
                    )));
                } else {
                    self.skip_next_ocm_wait = false;
                    self.stage.layers[layer].image_name = Some(img_name);
                }
            }
            19 => {
                // SC_19(mask_slot, image_name): LoadMask
                let mask_slot = self.arg_int(args, 0).max(0) as usize;
                let mask_name = self.arg_string_plain(args, 1)?;
                self.ensure_mask_len(mask_slot + 1);
                if !self.vfs.has_image(&mask_name) {
                    self.events.push(VmEvent::DiagnosticWarning(format!(
                        "SC_19 遮罩缺失已安全忽略: script={}, slot={mask_slot}, mask={mask_name}",
                        self.current_script
                    )));
                } else {
                    self.stage.masks[mask_slot] = Some(mask_name);
                }
            }
            20 => {
                // SC_20(layer, visible): SetLayerVisible
                let layer = self.arg_int(args, 0).max(0) as usize;
                let visible = self.arg_bool(args, 1);
                self.ensure_layer_len(layer + 1);
                self.stage.layers[layer].visible = visible;
            }
            21 => {
                // SC_21(layer, x, y): SetLayerPos
                let layer = self.arg_int(args, 0).max(0) as usize;
                let x = self.arg_int(args, 1);
                let y = self.arg_int(args, 2);
                self.ensure_layer_len(layer + 1);
                self.stage.layers[layer].x = x;
                self.stage.layers[layer].y = y;
            }
            22 => {
                // SC_22(layer, sx, sy, sw, sh): SetLayerSrcRect
                let layer = self.arg_int(args, 0).max(0) as usize;
                let sx = self.arg_int(args, 1);
                let sy = self.arg_int(args, 2);
                let sw = self.arg_int(args, 3);
                let sh = self.arg_int(args, 4);
                self.ensure_layer_len(layer + 1);
                let slot = &mut self.stage.layers[layer];
                slot.src_x = sx;
                slot.src_y = sy;
                slot.src_w = sw;
                slot.src_h = sh;
            }
            23 => {
                // SC_23(layer, mask_slot): BindLayerMask（mask_slot < 0 解除绑定）
                let layer = self.arg_int(args, 0).max(0) as usize;
                let mask_slot = self.arg_int(args, 1);
                self.ensure_layer_len(layer + 1);
                self.stage.layers[layer].mask_binding = if mask_slot < 0 {
                    None
                } else {
                    Some(mask_slot as usize)
                };
            }
            26 => {
                // SC_26: Flip / Transition
                // 3 种实证模式：
                // - 2 参: SC_26(-1, 1) -> Instant
                // - 4 参: SC_26(0, speed, skippable, 3) -> Crossfade
                // - 5 参: SC_26(1, speed, rule_mask_slot, skippable, 4) -> RuleMask
                let effects_on = self.is_effects_enabled();
                let mode = self.arg_int(args, 0);
                let kind = if !effects_on || mode < 0 || args.len() <= 2 {
                    TransitionKind::Instant
                } else if mode == 1 && args.len() >= 5 {
                    let speed = self.arg_int(args, 1);
                    let rule_slot = self.arg_int(args, 2).max(0) as usize;
                    let skippable = self.arg_bool(args, 3);
                    let rule_name = self.stage.masks.get(rule_slot).cloned().flatten();
                    TransitionKind::RuleMask {
                        speed,
                        rule_mask_slot: rule_slot,
                        rule_mask_name: rule_name,
                        skippable,
                    }
                } else {
                    let speed = self.arg_int(args, 1);
                    let skippable = self.arg_bool(args, 2);
                    TransitionKind::Crossfade { speed, skippable }
                };
                self.events.push(VmEvent::Transition(kind));
            }
            27 => {
                // SC_27(steps): SetTransitionSteps
                self.transition_steps = self.arg_int(args, 0);
            }
            61 => {
                // SC_61(layer, is_msg_layer): 标记图层随隐藏消息框联动
                let layer = self.arg_int(args, 0).max(0) as usize;
                let is_msg = self.arg_bool(args, 1);
                self.ensure_layer_len(layer + 1);
                self.stage.layers[layer].is_message_box_layer = is_msg;
            }
            89 => {
                // SC_89(idx, enabled): 图形特性开关
                let idx = self.arg_int(args, 0).max(0) as usize;
                let en = self.arg_bool(args, 1);
                if idx < self.stage.effect_flags.len() {
                    self.stage.effect_flags[idx] = en;
                }
            }
            106 => {
                // SC_106(layer): UnloadLayer（ver1.0 专属语义：卸载图层释放纹理）
                let layer = self.arg_int(args, 0).max(0) as usize;
                if let Some(slot) = self.stage.layers.get_mut(layer) {
                    slot.image_name = None;
                    slot.mask_binding = None;
                    slot.visible = false;
                }
                if let Some(m) = self.stage.masks.get_mut(layer) {
                    *m = None;
                }
                self.events.push(VmEvent::LayerCleared(layer));
            }
            135 => {
                // SC_135(mask_slot, image_name): RClick 穿透更新被挂起主舞台的对话框透明度 Mask
                let mask_slot = self.arg_int(args, 0).max(0) as usize;
                let mask_name = self.arg_string_plain(args, 1)?;
                if let Some(backup) = &mut self.rclick_backup {
                    if backup.stage.masks.len() <= mask_slot {
                        backup.stage.masks.resize(mask_slot + 1, None);
                    }
                    backup.stage.masks[mask_slot] = Some(mask_name);
                } else {
                    self.ensure_mask_len(mask_slot + 1);
                    self.stage.masks[mask_slot] = Some(mask_name);
                }
            }

            // ---------- 文本窗口与对白 ----------
            29 => {
                // SC_29(count): AllocTextWindows
                let count = self.arg_int(args, 0).max(0) as usize;
                self.stage.text_windows = vec![TextWindow::default(); count];
            }
            30 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                let font = self.arg_string_decoded(args, 1)?;
                let size = self.arg_int(args, 2);
                let weight = self.arg_int(args, 3);
                self.ensure_text_win_len(win + 1);
                let tw = &mut self.stage.text_windows[win];
                tw.font_name = font;
                tw.font_size = size;
                tw.font_weight = weight;
            }
            31 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                let italic = self.arg_bool(args, 1);
                let underline = self.arg_bool(args, 2);
                let strikeout = self.arg_bool(args, 3);
                self.ensure_text_win_len(win + 1);
                let tw = &mut self.stage.text_windows[win];
                tw.italic = italic;
                tw.underline = underline;
                tw.strikeout = strikeout;
            }
            32 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].antialias = self.arg_bool(args, 1);
            }
            33 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].bold_outline = self.arg_bool(args, 1);
            }
            34 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].shadow = self.arg_bool(args, 1);
            }
            35 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].text_color = [
                    self.arg_int(args, 1).clamp(0, 255) as u8,
                    self.arg_int(args, 2).clamp(0, 255) as u8,
                    self.arg_int(args, 3).clamp(0, 255) as u8,
                ];
            }
            36 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].shadow_color = [
                    self.arg_int(args, 1).clamp(0, 255) as u8,
                    self.arg_int(args, 2).clamp(0, 255) as u8,
                    self.arg_int(args, 3).clamp(0, 255) as u8,
                ];
            }
            37 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].shadow_offset =
                    [self.arg_int(args, 1), self.arg_int(args, 2)];
            }
            38 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                let rect = [
                    self.arg_int(args, 1),
                    self.arg_int(args, 2),
                    self.arg_int(args, 3),
                    self.arg_int(args, 4),
                ];
                let clip_rect = [
                    self.arg_int(args, 5),
                    self.arg_int(args, 6),
                    self.arg_int(args, 7),
                    self.arg_int(args, 8),
                ];
                self.ensure_text_win_len(win + 1);
                let tw = &mut self.stage.text_windows[win];
                tw.rect = rect;
                tw.clip_rect = clip_rect;
            }
            39 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].mode = self.arg_int(args, 1);
            }
            40 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].word_wrap = self.arg_bool(args, 1);
            }
            41 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].visible = self.arg_bool(args, 1);
            }
            42 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].backlog_enabled = self.arg_bool(args, 1);
            }
            43 => {
                let win = self.arg_int(args, 0).max(0) as usize;
                let spd = self.arg_int(args, 1);
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].text_speed_ms = spd;
            }
            44 => {
                // SC_44: ShowMessage
                // - 4 参: (win, text, mode=2, msg_id)
                // - 5 参: (win, voice_name, text, mode=3, msg_id)
                let win = self.arg_int(args, 0).max(0) as usize;
                let (voice_opt, text_arg_idx, msg_id_idx) = if args.len() >= 5 {
                    let v = self.arg_string_plain(args, 1)?;
                    // 4 条实证 `'0'` 空语音安全忽略
                    let voice = if v.is_empty() || v == "0" {
                        None
                    } else {
                        Some(v)
                    };
                    (voice, 2, 4)
                } else {
                    (None, 1, 3)
                };

                let raw_text = self.arg_raw_bytes(args, text_arg_idx)?;
                let parsed = decode_script_message(
                    raw_text,
                    self.language,
                    |i| self.int_var(i),
                    |i| self.common_int(i),
                );
                let msg_id = self.arg_int(args, msg_id_idx).max(0) as usize;
                let is_read = self.common_bool(msg_id);

                self.ensure_text_win_len(win + 1);
                if parsed.clear_screen && !parsed.has_visible_text() {
                    self.stage.text_windows[win].current_text.clear();
                } else {
                    let clean = parsed.text.trim_matches('\n').to_string();
                    self.stage.text_windows[win].current_text = clean;
                }

                // 若有语音且存在，触发 ch3 播放并记录用于 SC_112 重播
                let played_voice = match &voice_opt {
                    Some(v) if self.play_voice_internal(v) => {
                        self.last_voice = Some(v.clone());
                        Some(v.clone())
                    }
                    _ => None,
                };

                // 写入履历（仅启用履历的窗口且含可见文字）
                if self.stage.text_windows[win].backlog_enabled && parsed.has_visible_text() {
                    let entry_text = parsed.text.trim().to_string();
                    self.push_backlog(BacklogEntry {
                        msg_id,
                        text: entry_text,
                        voice: played_voice.clone(),
                    });
                }

                self.events.push(VmEvent::MessageUpdated {
                    win_id: win,
                    text: self.stage.text_windows[win].current_text.clone(),
                    voice: played_voice.clone(),
                    msg_id,
                    clear: parsed.clear_screen,
                });

                if parsed.wait_click {
                    self.suspend = VmSuspend::WaitMessage {
                        win_id: win,
                        text: self.stage.text_windows[win].current_text.clone(),
                        voice: played_voice,
                        msg_id,
                        is_read,
                    };
                } else if let Some(slot) = self.global.common_bools.get_mut(msg_id) {
                    *slot = true;
                }
            }
            60 => {
                // SC_60(): ToggleHideMessageBox
                self.toggle_hide_msgbox();
            }
            75 => {
                // SC_75(win, char_spacing, line_spacing)
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].char_spacing = self.arg_int(args, 1);
                self.stage.text_windows[win].line_spacing = self.arg_int(args, 2);
            }
            80 => {
                // SC_80(backlog_win, backlog_layer)
                self.stage.backlog_win = Some(self.arg_int(args, 0).max(0) as usize);
                self.stage.backlog_layer = Some(self.arg_int(args, 1).max(0) as usize);
            }
            81 => {
                // SC_81(btn_layer, sx, sy, w, h)
                self.stage.backlog_voice_icon = Some((
                    self.arg_int(args, 0).max(0) as usize,
                    self.arg_int(args, 1),
                    self.arg_int(args, 2),
                    self.arg_int(args, 3),
                    self.arg_int(args, 4),
                ));
            }
            82 => {
                // SC_82(): EnterBacklogModal
                self.enter_backlog_modal();
            }
            83 => {
                // SC_83(): BacklogScrollPrev
                self.backlog_scroll_prev();
            }
            84 => {
                // SC_84(): BacklogScrollNext
                self.backlog_scroll_next();
            }
            86 => {
                // SC_86(enabled): 全局履历初始标志（INIT 调用 false，不覆盖各窗口配置）
            }
            112 => {
                // SC_112(win): 重播主窗上一条语音
                self.replay_last_voice();
            }
            128 => {
                // SC_128(win, redraw)
                let win = self.arg_int(args, 0).max(0) as usize;
                if let Some(tw) = self.stage.text_windows.get(win) {
                    self.events.push(VmEvent::MessageUpdated {
                        win_id: win,
                        text: tw.current_text.clone(),
                        voice: None,
                        msg_id: 0,
                        clear: false,
                    });
                }
            }
            129 => {
                // SC_129(win): ClearTextWindow
                let win = self.arg_int(args, 0).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].current_text.clear();
            }

            // ---------- 音频 9 声道与 Pan ----------
            45 => {
                // SC_45(count): AllocSoundChannels (9)
                let count = self.arg_int(args, 0).max(0) as usize;
                self.audio_channels = (0..count)
                    .map(|ch| AudioChannelState {
                        channel: ch,
                        volume: if ch == 0 { 42 } else { 100 },
                        ..Default::default()
                    })
                    .collect();
            }
            46 => {
                // SC_46(ch, pack_idx): BindChannelSoundPack
                let ch = self.arg_int(args, 0).max(0) as usize;
                let pack = self.arg_int(args, 1).max(0) as usize;
                self.ensure_audio_ch_len(ch + 1);
                self.audio_channels[ch].pack_idx = Some(pack);
            }
            47 => {
                // SC_47(ch, is_stream): SetChannelStreamMode
                let ch = self.arg_int(args, 0).max(0) as usize;
                let is_stream = self.arg_bool(args, 1);
                self.ensure_audio_ch_len(ch + 1);
                self.audio_channels[ch].is_stream = is_stream;
            }
            48 => {
                // SC_48(ch, sound_name, is_loop): PlaySound
                let ch = self.arg_int(args, 0).max(0) as usize;
                let name = self.arg_string_plain(args, 1)?;
                let is_loop = self.arg_bool(args, 2);
                self.ensure_audio_ch_len(ch + 1);
                let is_bgm = ch == 0 || self.audio_channels[ch].is_stream;
                let exists = if is_bgm {
                    self.vfs.has_bgm(&name)
                } else {
                    self.vfs.has_sound(&name)
                };
                if exists {
                    self.audio_channels[ch].playing = Some(name.clone());
                    self.audio_channels[ch].is_loop = is_loop;
                    self.events.push(VmEvent::AudioPlay {
                        channel: ch,
                        name,
                        is_loop,
                        is_bgm,
                    });
                } else {
                    self.events.push(VmEvent::DiagnosticWarning(format!(
                        "SC_48 音频缺失已忽略: ch={ch}, name={name}"
                    )));
                }
            }
            49 => {
                // SC_49(count): AllocSoundPacks
                let count = self.arg_int(args, 0).max(0) as usize;
                self.sound_packs = vec![None; count];
            }
            50 => {
                // SC_50(pack_idx, pack_name): MountSoundPack
                let idx = self.arg_int(args, 0).max(0) as usize;
                let name = self.arg_string_plain(args, 1)?;
                if self.sound_packs.len() <= idx {
                    self.sound_packs.resize(idx + 1, None);
                }
                self.sound_packs[idx] = Some(name);
            }
            51 => {
                // SC_51(ch): StopSound
                let ch = self.arg_int(args, 0).max(0) as usize;
                if let Some(state) = self.audio_channels.get_mut(ch) {
                    state.playing = None;
                    state.is_loop = false;
                }
                self.events.push(VmEvent::AudioStop { channel: ch });
            }
            52 => {
                // SC_52(win, voice_ch)
                let win = self.arg_int(args, 0).max(0) as usize;
                let ch = self.arg_int(args, 1).max(0) as usize;
                self.ensure_text_win_len(win + 1);
                self.stage.text_windows[win].voice_channel = Some(ch);
            }
            65 => {
                // SC_65(ch, &COM[5+ch]): BindChannelVolumeRef
                let ch = self.arg_int(args, 0).max(0) as usize;
                let vref = self.arg_ref(args, 1);
                self.ensure_audio_ch_len(ch + 1);
                self.audio_channels[ch].volume_ref = vref;
                if let Some(r) = vref {
                    let vol = self.read_var_int(r);
                    self.audio_channels[ch].volume = vol;
                    self.events.push(VmEvent::AudioVolumeChanged {
                        channel: ch,
                        volume: vol,
                        db: volume_to_db(vol),
                    });
                }
            }
            67 => {
                // SC_67(ch): ApplyChannelVolume
                let ch = self.arg_int(args, 0).max(0) as usize;
                self.ensure_audio_ch_len(ch + 1);
                if let Some(r) = self.audio_channels[ch].volume_ref {
                    let vol = self.read_var_int(r);
                    self.audio_channels[ch].volume = vol;
                    self.events.push(VmEvent::AudioVolumeChanged {
                        channel: ch,
                        volume: vol,
                        db: volume_to_db(vol),
                    });
                }
            }
            125 => {
                // SC_125(ch, fade_ms): FadeOutSound
                let ch = self.arg_int(args, 0).max(0) as usize;
                let ms = self.arg_int(args, 1).max(0) as u32;
                if let Some(state) = self.audio_channels.get_mut(ch) {
                    state.playing = None;
                    state.is_loop = false;
                }
                self.events.push(VmEvent::AudioFadeOut { channel: ch, ms });
            }
            131 => {
                // SC_131(ch, &COM[16+ch]): BindChannelPanRef
                let ch = self.arg_int(args, 0).max(0) as usize;
                let pref = self.arg_ref(args, 1);
                self.ensure_audio_ch_len(ch + 1);
                self.audio_channels[ch].pan_ref = pref;
                if let Some(r) = pref {
                    let pan = self.read_var_int(r);
                    self.audio_channels[ch].pan = pan;
                    self.events.push(VmEvent::AudioPanChanged { channel: ch, pan });
                }
            }
            132 => {
                // SC_132(ch): ApplyChannelPan
                let ch = self.arg_int(args, 0).max(0) as usize;
                self.ensure_audio_ch_len(ch + 1);
                if let Some(r) = self.audio_channels[ch].pan_ref {
                    let pan = self.read_var_int(r);
                    self.audio_channels[ch].pan = pan;
                    self.events.push(VmEvent::AudioPanChanged { channel: ch, pan });
                }
            }

            // ---------- 系统按钮、可点击热区与交互 ----------
            54 => {
                // SC_54(count): AllocSysButtons
                let count = self.arg_int(args, 0).max(0) as usize;
                self.stage.sys_buttons = (0..count)
                    .map(|id| SysButton {
                        id,
                        ..Default::default()
                    })
                    .collect();
            }
            55 => {
                // SC_55(layer): SetSysButtonLayer
                self.stage.sys_button_layer = Some(self.arg_int(args, 0).max(0) as usize);
            }
            56 => {
                // SC_56(btn_id, visible)
                let id = self.arg_int(args, 0).max(0) as usize;
                let vis = self.arg_bool(args, 1);
                if let Some(btn) = self.stage.sys_buttons.get_mut(id) {
                    btn.visible = vis;
                }
            }
            57 => {
                // SC_57(btn_id, enabled)
                let id = self.arg_int(args, 0).max(0) as usize;
                let en = self.arg_bool(args, 1);
                if let Some(btn) = self.stage.sys_buttons.get_mut(id) {
                    btn.enabled = en;
                }
            }
            58 => {
                // SC_58(btn_id, dx, dy, sx, sy, w, h, script_name, mode)
                let id = self.arg_int(args, 0).max(0) as usize;
                let dx = self.arg_int(args, 1);
                let dy = self.arg_int(args, 2);
                let sx = self.arg_int(args, 3);
                let sy = self.arg_int(args, 4);
                let w = self.arg_int(args, 5);
                let h = self.arg_int(args, 6);
                let script_name = self.arg_string_plain(args, 7)?;
                let mode = self.arg_int(args, 8);
                if self.stage.sys_buttons.len() <= id {
                    self.stage.sys_buttons.resize_with(id + 1, Default::default);
                }
                let btn = &mut self.stage.sys_buttons[id];
                btn.id = id;
                btn.dx = dx;
                btn.dy = dy;
                btn.sx = sx;
                btn.sy = sy;
                btn.w = w;
                btn.h = h;
                btn.script_name = script_name;
                btn.mode = mode;
            }
            59 => {
                // SC_59(btn_id, hover_ch, hover_se, click_ch, click_se)
                let id = self.arg_int(args, 0).max(0) as usize;
                let h_ch = self.arg_int(args, 1);
                let h_se = self.arg_string_plain(args, 2)?;
                let c_ch = self.arg_int(args, 3);
                let c_se = self.arg_string_plain(args, 4)?;
                if let Some(btn) = self.stage.sys_buttons.get_mut(id) {
                    btn.hover_se = if h_ch >= 0 { Some((h_ch, h_se)) } else { None };
                    btn.click_se = if c_ch >= 0 { Some((c_ch, c_se)) } else { None };
                }
            }
            68 => {
                // SC_68(layer, h_ch, h_se, c_ch, c_se, [dx, dy, sx, sy, w, h, enabled] * N, argc)
                if args.len() < 6 {
                    return Err(LcseError::VmRuntime("SC_68 参数不足".into()));
                }
                let chip_layer = self.arg_int(args, 0).max(0) as usize;
                let h_ch = self.arg_int(args, 1);
                let h_se = self.arg_string_plain(args, 2)?;
                let c_ch = self.arg_int(args, 3);
                let c_se = self.arg_string_plain(args, 4)?;
                // 最后一个参数是变参总数 argc，主体区间为 args[5 .. args.len() - 1]
                let body = &args[5..args.len() - 1];
                let count = body.len() / 7;
                let mut items = Vec::with_capacity(count);
                for idx in 0..count {
                    let b = idx * 7;
                    items.push(ClickableItem {
                        index: idx,
                        dx: self.value_as_int(&body[b]),
                        dy: self.value_as_int(&body[b + 1]),
                        sx: self.value_as_int(&body[b + 2]),
                        sy: self.value_as_int(&body[b + 3]),
                        w: self.value_as_int(&body[b + 4]),
                        h: self.value_as_int(&body[b + 5]),
                        enabled: self.value_as_bool(&body[b + 6]),
                    });
                }
                self.stage.clickable_map = Some(ClickableMap {
                    chip_layer,
                    hover_se: if h_ch >= 0 { Some((h_ch, h_se)) } else { None },
                    click_se: if c_ch >= 0 { Some((c_ch, c_se)) } else { None },
                    items,
                });
            }
            69 => {
                // SC_69(): ClearClickableMap
                self.stage.clickable_map = None;
            }
            70 => {
                // SC_70(&out_idx, allow_cancel): WaitClickableMap
                self.pending_out_ref = self.arg_ref(args, 0);
                let allow_cancel = self.arg_bool(args, 1);
                self.suspend = VmSuspend::WaitClickableMap { allow_cancel };
            }
            71 => {
                // SC_71(idx, dx, dy, sx, sy, w, h, enabled): UpdateClickableButton
                let idx = self.arg_int(args, 0).max(0) as usize;
                let dx = self.arg_int(args, 1);
                let dy = self.arg_int(args, 2);
                let sx = self.arg_int(args, 3);
                let sy = self.arg_int(args, 4);
                let w = self.arg_int(args, 5);
                let h = self.arg_int(args, 6);
                let enabled = self.arg_bool(args, 7);
                if let Some(map) = &mut self.stage.clickable_map {
                    if let Some(item) = map.items.get_mut(idx) {
                        item.dx = dx;
                        item.dy = dy;
                        item.sx = sx;
                        item.sy = sy;
                        item.w = w;
                        item.h = h;
                        item.enabled = enabled;
                    }
                }
            }
            73 => {
                // SC_73(enabled): SetRightClickEnabled
                self.right_click_enabled = self.arg_bool(args, 0);
            }
            76 => {
                // SC_76(): ToggleSkipMode
                self.toggle_skip_mode();
            }
            77 => {
                // SC_77(msg, title, dialog_type, &out_res)
                // 注意：若前面分支存在历史参数（防御性取后 4 参）
                let base = args.len().saturating_sub(4);
                let raw_msg = self.arg_raw_bytes(args, base)?;
                let parsed_msg = decode_script_message(
                    raw_msg,
                    self.language,
                    |i| self.int_var(i),
                    |i| self.common_int(i),
                );
                let message = trim_choice_text(&parsed_msg.text);
                let title = trim_choice_text(&self.arg_string_decoded(args, base + 1)?);
                let dialog_type = self.arg_int(args, base + 2);
                let out_ref = self.arg_ref(args, base + 3);

                // 按用户设计决策：屏蔽 INIT 首次启动桌面全屏确认框，直接默认 4:3 原比例居中
                if self.current_script.eq_ignore_ascii_case("INIT")
                    && message.contains("フルスクリーン")
                {
                    if let Some(r) = out_ref {
                        self.write_var_int(r, 0);
                    }
                } else {
                    self.pending_out_ref = out_ref;
                    self.suspend = VmSuspend::WaitConfirmDialog {
                        title,
                        message,
                        dialog_type,
                    };
                }
            }
            79 => {
                // SC_79(win_id, &out_idx, opt0, opt1, ..., argc): 纯数据选择支挂起态（红线 #4）
                if args.len() < 4 {
                    return Err(LcseError::VmRuntime("SC_79 参数不足".into()));
                }
                let win_id = self.arg_int(args, 0).max(0) as usize;
                let out_ref = self.arg_ref(args, 1);
                let mut choices = Vec::new();
                // args[2 .. args.len() - 1] 为全部选项文本，末参为 argc
                for idx in 2..args.len() - 1 {
                    let raw = self.arg_raw_bytes(args, idx)?;
                    let parsed = decode_script_message(
                        raw,
                        self.language,
                        |i| self.int_var(i),
                        |i| self.common_int(i),
                    );
                    choices.push(trim_choice_text(&parsed.text));
                }
                self.set_auto_mode(false);
                self.set_skip_mode(false);
                self.pending_out_ref = out_ref;
                self.suspend = VmSuspend::WaitChoice { win_id, choices };
            }
            85 => {
                // SC_85(): SwitchObjectsRC() —— 退出 RCLICK 恢复主舞台（ver1.0 专属核心语义！）
                self.restore_from_rclick();
            }
            87 => {
                // SC_87(btn_id): BindEraseMsgButtonId
                self.stage.erase_msg_btn_id = Some(self.arg_int(args, 0).max(0) as usize);
            }
            88 => {
                // SC_88(btn_id): BindBacklogButtonId
                self.stage.backlog_btn_id = Some(self.arg_int(args, 0).max(0) as usize);
            }
            121 => {
                // SC_121(): ToggleAutoMode
                self.toggle_auto_mode();
            }

            // ---------- 配置绑定、存读档与系统杂项 ----------
            62 => {
                self.screen_mode_ref = self.arg_ref(args, 0);
            }
            63 => {
                self.effect_enabled_ref = self.arg_ref(args, 0);
            }
            64 => {
                self.instant_text_ref = self.arg_ref(args, 0);
            }
            66 => {
                // SC_66(): ApplyScreenMode
                let mode = self
                    .screen_mode_ref
                    .map(|r| self.read_var_int(r))
                    .unwrap_or_else(|| self.common_int(0));
                self.events.push(VmEvent::ScreenModeChanged { mode });
                self.persist_global_best_effort();
            }
            74 => {
                self.skip_all_ref = self.arg_ref(args, 0);
            }
            91 => {
                // SC_91(): EnableSaveAndSystem（INIT 结束进标题前调用，留存干净主舞台基线模板）
                self.system_ready = true;
                if self.init_stage_template.is_none() {
                    let mut tpl = self.stage.clone();
                    tpl.clickable_map = None;
                    tpl.save_load_menu = None;
                    tpl.msgbox_hidden = false;
                    for slot in &mut tpl.layers {
                        slot.visible = false;
                    }
                    for tw in &mut tpl.text_windows {
                        tw.current_text.clear();
                    }
                    self.init_stage_template = Some(tpl);
                }
                self.persist_global_best_effort();
            }
            92 => {
                // SC_92(): ReturnToTitleFromRClick
                self.return_to_title_safe()?;
            }
            94 => {
                // SC_94(w, h): SetThumbnailSize (160, 120)
                let w = self.arg_int(args, 0).max(1) as u32;
                let h = self.arg_int(args, 1).max(1) as u32;
                self.thumbnail_size = (w, h);
            }
            95 => {
                // SC_95(slot): SaveGame（保存到常规槽位 0..99）
                let slot = self.arg_int(args, 0).max(0) as usize;
                self.save_to_slot(SaveSlotKind::Normal(slot), None)?;
            }
            96 => {
                // SC_96(slot): LoadGame（从常规槽位 0..99 读档恢复）
                let slot = self.arg_int(args, 0).max(0) as usize;
                self.load_from_slot(SaveSlotKind::Normal(slot))?;
            }
            97 => {
                // SC_97(text_win, &B[15], h_ch, h_se, c_ch, c_se, chip_layer, 0, 0, 8, 46, [9 params]*23, 218)
                let text_win = self.arg_int(args, 0).max(0) as usize;
                let is_save_mode = if self.current_script.eq_ignore_ascii_case("_LOADATTITLE") {
                    false
                } else {
                    self.arg_bool(args, 1)
                };
                let chip_layer = self.arg_int(args, 6).max(0) as usize;
                let page = (self.common_int(886).clamp(0, 4)) as usize;
                let mut slot_ids = Vec::with_capacity(20);
                // 解析前 20 项的真实槽位号（每项 9 参数，起始偏移 11，第 7 偏移为 slot_id）
                for i in 0..20 {
                    let slot_arg_idx = 11 + i * 9 + 7;
                    let slot_id = if slot_arg_idx < args.len() {
                        self.arg_int(args, slot_arg_idx).max(0) as usize
                    } else {
                        page * 20 + i
                    };
                    slot_ids.push(slot_id);
                }
                self.stage.save_load_menu = Some(SaveLoadMenuState {
                    text_win,
                    chip_layer,
                    is_save_mode,
                    page,
                    slot_ids,
                });
            }
            98 => {
                // SC_98([redraw]): CloseSaveLoadMenu
                self.stage.save_load_menu = None;
            }
            99 => {
                // SC_99(&out_idx, allow_cancel): WaitSaveLoad（大卡片桥接挂起态，红线 #5）
                self.pending_out_ref = self.arg_ref(args, 0);
                let allow_cancel = self.arg_bool(args, 1);
                let (is_save_mode, page) = self
                    .stage
                    .save_load_menu
                    .as_ref()
                    .map(|m| (m.is_save_mode, m.page))
                    .unwrap_or((self.bool_var(15), self.common_int(886).clamp(0, 4) as usize));
                self.suspend = VmSuspend::WaitSaveLoad {
                    is_save_mode,
                    page,
                    allow_cancel,
                };
            }
            100 => {
                // SC_100(...): RefreshSaveLoadSlotItem
                self.events.push(VmEvent::SaveSlotsChanged);
            }
            114 => {
                // SC_114(): ResetTitleState（_TITLE 开头清理状态）
                self.set_auto_mode(false);
                self.set_skip_mode(false);
                self.backlog_return_suspend = None;
                self.backlog.clear();
                self.backlog_scroll = 0;
                self.last_voice = None;
                self.stage.msgbox_hidden = false;
                for btn in &mut self.stage.sys_buttons {
                    btn.visible = false;
                    btn.enabled = false;
                }
                if let Some(slot) = self.bool_vars.get_mut(15) {
                    *slot = false;
                }
                if let Some(slot) = self.bool_vars.get_mut(17) {
                    *slot = false;
                }
                self.purge_background_textures();
                // 停止除 BGM 之外的所有音效/语音/BGV（ch 1..8）
                for ch in 1..self.audio_channels.len() {
                    if self.audio_channels[ch].playing.is_some() {
                        self.audio_channels[ch].playing = None;
                        self.audio_channels[ch].is_loop = false;
                        self.events.push(VmEvent::AudioStop { channel: ch });
                    }
                }
            }
            119 => {
                // SC_119(&COM[3]): BindAutoSpeedRef
                self.auto_speed_ref = self.arg_ref(args, 0);
            }
            126 => {
                // SC_126(): EngineInit（INIT 第 0 条指令，加载持久化全局进度）
                if let Some(mgr) = &self.save_manager {
                    if let Ok(mut loaded) = mgr.load_global() {
                        loaded.normalize(self.necemem.n_common_int, self.necemem.n_common_bool);
                        self.global = loaded;
                    }
                }
            }
            unknown => {
                return Err(LcseError::UnknownSyscall {
                    script: self.current_script.clone(),
                    pc: self.pc.saturating_sub(1),
                    syscall_id: unknown,
                });
            }
        }
        Ok(())
    }

    // ==================== 内部辅助函数 ====================

    fn load_script_cached(&mut self, name: &str) -> Result<Arc<SnxScript>> {
        let key = name.to_ascii_lowercase();
        if let Some(cached) = self.script_cache.get(&key) {
            return Ok(Arc::clone(cached));
        }
        let raw = self.vfs.read_script_raw(name)?;
        let parsed = Arc::new(SnxScript::parse_encrypted(name.to_string(), &raw)?);
        self.script_cache.insert(key, Arc::clone(&parsed));
        Ok(parsed)
    }

    fn resolve_var_ref(&mut self, base: usize, scope: u32) -> Result<VarRef> {
        let offset = if scope % 2 == 1 {
            self.pop_int()?.max(0) as usize
        } else {
            0
        };
        let idx = base.saturating_add(offset);
        match scope {
            0 | 1 => Ok(VarRef::Int(idx)),
            2 | 3 => Ok(VarRef::Bool(idx)),
            6 | 7 => Ok(VarRef::ConstInt(idx)),
            12 | 13 => Ok(VarRef::CommonInt(idx)),
            other => Err(LcseError::VmRuntime(format!(
                "未知变量作用域 scope={other} (base={base})"
            ))),
        }
    }

    fn read_var_value(&self, var_ref: VarRef) -> Value {
        match var_ref {
            VarRef::Int(i) => Value::Int(self.int_var(i)),
            VarRef::Bool(i) => Value::Bool(self.bool_var(i)),
            VarRef::CommonInt(i) => Value::Int(self.common_int(i)),
            VarRef::ConstInt(i) => Value::Int(self.necemem.const_ints.get(i).copied().unwrap_or(0)),
        }
    }

    fn read_var_int(&self, var_ref: VarRef) -> i32 {
        match var_ref {
            VarRef::Int(i) => self.int_var(i),
            VarRef::Bool(i) => i32::from(self.bool_var(i)),
            VarRef::CommonInt(i) => self.common_int(i),
            VarRef::ConstInt(i) => self.necemem.const_ints.get(i).copied().unwrap_or(0),
        }
    }

    fn write_var_int(&mut self, var_ref: VarRef, val: i32) {
        match var_ref {
            VarRef::Int(i) => {
                if i < self.int_vars.len() {
                    self.int_vars[i] = val;
                }
            }
            VarRef::Bool(i) => {
                if i < self.bool_vars.len() {
                    self.bool_vars[i] = val != 0;
                }
            }
            VarRef::CommonInt(i) => {
                if i < self.global.common_ints.len() {
                    self.global.common_ints[i] = val;
                }
            }
            VarRef::ConstInt(_) => {}
        }
    }

    fn write_var_value(&mut self, var_ref: VarRef, val: &Value) {
        let int_val = self.value_as_int(val);
        self.write_var_int(var_ref, int_val);
    }

    fn value_as_int(&self, val: &Value) -> i32 {
        match val {
            Value::Int(n) => *n,
            Value::Bool(b) => i32::from(*b),
            Value::Ref(r) => self.read_var_int(*r),
            Value::RawStr(_) => 0,
        }
    }

    fn value_as_bool(&self, val: &Value) -> bool {
        match val {
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Ref(r) => self.read_var_int(*r) != 0,
            Value::RawStr(s) => !s.is_empty(),
        }
    }

    fn pop_int(&mut self) -> Result<i32> {
        let v = self
            .value_stack
            .pop()
            .ok_or_else(|| LcseError::VmRuntime("栈下溢 (expect Int)".into()))?;
        Ok(self.value_as_int(&v))
    }

    fn pop_bool(&mut self) -> Result<bool> {
        let v = self
            .value_stack
            .pop()
            .ok_or_else(|| LcseError::VmRuntime("栈下溢 (expect Bool)".into()))?;
        Ok(self.value_as_bool(&v))
    }

    fn arg_int(&self, args: &[Value], idx: usize) -> i32 {
        args.get(idx).map(|v| self.value_as_int(v)).unwrap_or(0)
    }

    fn arg_bool(&self, args: &[Value], idx: usize) -> bool {
        args.get(idx)
            .map(|v| self.value_as_bool(v))
            .unwrap_or(false)
    }

    fn arg_ref(&self, args: &[Value], idx: usize) -> Option<VarRef> {
        match args.get(idx) {
            Some(Value::Ref(r)) => Some(*r),
            _ => None,
        }
    }

    fn arg_raw_bytes<'a>(&self, args: &'a [Value], idx: usize) -> Result<&'a [u8]> {
        match args.get(idx) {
            Some(Value::RawStr(bytes)) => Ok(bytes.as_slice()),
            other => Err(LcseError::VmRuntime(format!(
                "Syscall 参数 {idx} 期望字符串，实际为 {other:?}"
            ))),
        }
    }

    /// 获取资产名/脚本名（不做 UIF 汉字替换，保持 ASCII/原始文件名）
    fn arg_string_plain(&self, args: &[Value], idx: usize) -> Result<String> {
        let raw = self.arg_raw_bytes(args, idx)?;
        Ok(decode_cp932_plain(raw, LanguageMode::Japanese))
    }

    /// 获取面向玩家的展示文本（应用当前语种路由）
    fn arg_string_decoded(&self, args: &[Value], idx: usize) -> Result<String> {
        let raw = self.arg_raw_bytes(args, idx)?;
        Ok(decode_cp932_plain(raw, self.language))
    }

    fn is_effects_enabled(&self) -> bool {
        self.effect_enabled_ref
            .map(|r| self.read_var_int(r) != 0)
            .unwrap_or_else(|| self.common_int(1) != 0)
    }

    fn ensure_layer_len(&mut self, len: usize) {
        if self.stage.layers.len() < len {
            self.stage.layers.resize_with(len, LayerSlot::default);
        }
    }

    fn ensure_mask_len(&mut self, len: usize) {
        if self.stage.masks.len() < len {
            self.stage.masks.resize(len, None);
        }
    }

    fn ensure_text_win_len(&mut self, len: usize) {
        if self.stage.text_windows.len() < len {
            self.stage
                .text_windows
                .resize_with(len, TextWindow::default);
        }
    }

    fn ensure_audio_ch_len(&mut self, len: usize) {
        while self.audio_channels.len() < len {
            let ch = self.audio_channels.len();
            self.audio_channels.push(AudioChannelState {
                channel: ch,
                volume: if ch == 0 { 42 } else { 100 },
                ..Default::default()
            });
        }
    }

    fn play_voice_internal(&mut self, voice_name: &str) -> bool {
        if voice_name.is_empty() || voice_name == "0" || !self.vfs.has_sound(voice_name) {
            return false;
        }
        let voice_ch = self
            .stage
            .text_windows
            .first()
            .and_then(|w| w.voice_channel)
            .unwrap_or(3);
        self.ensure_audio_ch_len(voice_ch + 1);
        self.audio_channels[voice_ch].playing = Some(voice_name.to_string());
        self.audio_channels[voice_ch].is_loop = false;
        self.events.push(VmEvent::AudioPlay {
            channel: voice_ch,
            name: voice_name.to_string(),
            is_loop: false,
            is_bgm: false,
        });
        true
    }

    fn stop_all_audio(&mut self) {
        for ch in &mut self.audio_channels {
            ch.playing = None;
            ch.is_loop = false;
            self.events.push(VmEvent::AudioStop {
                channel: ch.channel,
            });
        }
    }

    fn push_backlog(&mut self, entry: BacklogEntry) {
        if self.backlog.len() >= MAX_BACKLOG_ENTRIES {
            self.backlog.remove(0);
        }
        self.backlog.push(entry);
        self.backlog_scroll = self.backlog.len().saturating_sub(1);
        self.events.push(VmEvent::BacklogUpdated);
    }

    fn restore_from_rclick(&mut self) {
        self.in_rclick = false;
        self.persist_global_best_effort();
        if let Some(backup) = self.rclick_backup.take() {
            self.current_script = backup.current_script;
            self.pc = backup.pc;
            self.call_stack = backup.call_stack;
            self.stage = backup.stage;
            self.suspend = backup.suspend;
            self.pending_out_ref = backup.pending_out_ref;
            self.value_stack.clear();
            self.right_click_enabled = true;
            // 通知表现层立即补绘主舞台（0 残留）
            self.events.push(VmEvent::Transition(TransitionKind::Instant));
        }
    }

    fn current_summary_text(&self, snap: &VmSnapshot) -> String {
        if let Some(tw) = snap.stage.text_windows.first() {
            let trimmed = tw.current_text.trim();
            if !trimmed.is_empty() {
                return trimmed.chars().take(48).collect();
            }
        }
        if let Some(last) = snap.backlog.last() {
            return last.text.chars().take(48).collect();
        }
        format!("脚本 {}", snap.current_script)
    }

    fn persist_global_best_effort(&self) {
        if let Some(mgr) = &self.save_manager {
            let _ = mgr.save_global(&self.global);
        }
    }

    /// 静态解析 `_OCM` 字节码，构建 `(page, group_idx) -> Vec<(com_idx, lower_img_name)>` 精确表
    fn init_ocm_groups_index(&mut self) {
        let Ok(script) = self.load_script_cached("_OCM") else {
            return;
        };
        let mut cur_page: Option<usize> = None;
        let mut cur_group: Option<usize> = None;
        let mut last_com_idx: Option<usize> = None;
        let mut prev_var: Option<(u32, u32)> = None;
        let mut prev_imm: Option<u32> = None;
        let mut last_str: Option<String> = None;

        for inst in &script.instructions {
            match inst.op {
                OpCode::PushVar => {
                    prev_var = Some((inst.a2, inst.a1));
                    prev_imm = None;
                }
                OpCode::PushImm => {
                    if inst.a1 == 0 {
                        prev_imm = Some(inst.a2);
                    } else if inst.a1 == 2 {
                        if let Ok(raw) = script.get_raw_string(inst.a2) {
                            last_str = Some(
                                decode_cp932_plain(raw, LanguageMode::Japanese)
                                    .to_ascii_lowercase(),
                            );
                        }
                    }
                }
                OpCode::Cmp => {
                    if inst.a1 == 0 {
                        // == 比较：识别 I[6] == page 与 I[2] == group
                        if let (Some((0, 6)), Some(p)) = (prev_var, prev_imm) {
                            if p < 10 {
                                cur_page = Some(p as usize);
                                cur_group = None;
                            }
                        } else if let (Some((0, 2)), Some(g)) = (prev_var, prev_imm) {
                            if cur_page.is_some() && g < 20 {
                                cur_group = Some(g as usize);
                            } else {
                                cur_group = None;
                            }
                        }
                    } else if inst.a1 == 1 {
                        // != 比较：识别 COM[k] != 0
                        if let (Some((12, com_idx)), Some(0)) = (prev_var, prev_imm) {
                            last_com_idx = Some(com_idx as usize);
                        }
                    }
                    prev_var = None;
                    prev_imm = None;
                }
                OpCode::Syscall if inst.a1 == 18 => {
                    if let (Some(p), Some(g), Some(com_idx), Some(img)) =
                        (cur_page, cur_group, last_com_idx, last_str.take())
                    {
                        if !img.starts_with("_o_cm_") && !img.starts_with("bg_") {
                            self.ocm_groups
                                .entry((p, g))
                                .or_default()
                                .push((com_idx, img));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// 将 RGBA8 图像在 CPU 内存中编码为轻量 PNG 字节流（零 GPU 回读）
fn encode_rgba_png(img: &RgbaImage) -> Vec<u8> {
    if img.width == 0 || img.height == 0 || img.pixels.len() != img.byte_len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.width, img.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let Ok(mut writer) = enc.write_header() else {
            return Vec::new();
        };
        if writer.write_image_data(&img.pixels).is_err() {
            return Vec::new();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directsound_volume_to_db_matches_spec() {
        assert_eq!(volume_to_db(0), -80.0);
        assert!((volume_to_db(100) - 0.0).abs() < 1e-5);
        assert!((volume_to_db(50) - (-6.0206)).abs() < 1e-3);
        assert!((volume_to_db(42) - (-7.535)).abs() < 1e-2);
    }
}
