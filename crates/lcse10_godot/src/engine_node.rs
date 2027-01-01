#![allow(clippy::result_large_err)]
//! `GdLcse10Engine` —— 暴露给 Godot 4.3 哑终端的单一核心桥接节点

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;

use godot::prelude::*;
use serde::Serialize;

use lcse10_core::compositing::decode_png_gray;
use lcse10_core::save::{GlobalProgressStats, SaveManager, SaveSlotKind, SaveSlotSummary};
use lcse10_core::vfs::Vfs;
use lcse10_core::vm::{
    Lcse10Vm, TransitionKind, VmEvent, VmSuspend,
};

/// 单步推进最大字节码安全上限（防止异常脚本死循环卡死主线程）
const MAX_VM_STEPS: usize = 200_000;
/// 固定舞台图层槽位数（layer 0..13）
const FIXED_LAYER_COUNT: usize = 14;

#[derive(Serialize)]
struct ProbeReportDto {
    complete: bool,
    missing_files: Vec<String>,
    bgm_count: usize,
    font_path: String,
}

#[derive(Serialize)]
struct LayerDto {
    index: usize,
    visible: bool,
    has_image: bool,
    texture_dirty: bool,
    cleared: bool,
    x: i32,
    y: i32,
    src_x: i32,
    src_y: i32,
    src_w: i32,
    src_h: i32,
    is_message_box_layer: bool,
}

#[derive(Serialize)]
struct SysButtonDto {
    id: usize,
    dx: i32,
    dy: i32,
    sx: i32,
    sy: i32,
    w: i32,
    h: i32,
    visible: bool,
    enabled: bool,
    script_name: String,
}

#[derive(Serialize)]
struct ClickableItemDto {
    index: usize,
    dx: i32,
    dy: i32,
    sx: i32,
    sy: i32,
    w: i32,
    h: i32,
    enabled: bool,
}

#[derive(Serialize)]
struct ClickableMapDto {
    chip_layer: usize,
    items: Vec<ClickableItemDto>,
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum EventDto {
    WindowTitle { title: String },
    Transition {
        mode: String,
        speed: i32,
        skippable: bool,
        rule_mask_name: Option<String>,
    },
    LayerCleared { layer: usize },
    StageReset,
    AudioPlay {
        channel: usize,
        name: String,
        is_loop: bool,
        is_bgm: bool,
    },
    AudioStop { channel: usize },
    AudioFadeOut { channel: usize, ms: u32 },
    AudioVolume { channel: usize, volume: i32, db: f32 },
    AudioPan { channel: usize, pan: i32 },
    ScreenModeChanged { mode: i32 },
    HideMessageBox { hidden: bool },
    AutoMode { enabled: bool },
    SkipMode { enabled: bool },
    BacklogUpdated,
    SaveSlotsChanged,
    RequestExitGame,
    Warning { message: String },
}

#[derive(Serialize)]
struct SnapshotDto {
    ok: bool,
    error: String,
    suspend_kind: String,
    wait_ms: u32,
    wait_skippable: bool,
    click_timeout_ms: i32,
    script_name: String,
    pc: usize,
    window_title: String,
    in_rclick: bool,
    in_gameplay: bool,
    in_reading: bool,
    is_pre_title: bool,
    is_fullscreen_ui: bool,
    screen_mode: i32,
    effects_enabled: bool,
    instant_text: bool,
    text_speed_ms: i32,
    auto_speed: i32,
    skip_all: bool,
    auto_mode: bool,
    skip_mode: bool,
    msgbox_hidden: bool,
    right_click_enabled: bool,
    message_text: String,
    message_voice: String,
    message_id: usize,
    message_is_read: bool,
    message_win_visible: bool,
    message_rect: [i32; 4],
    choices: Vec<String>,
    save_load_is_save: bool,
    save_load_page: usize,
    save_load_allow_cancel: bool,
    confirm_title: String,
    confirm_message: String,
    confirm_type: i32,
    ocm_cg_index: usize,
    ocm_cg_total: usize,
    sys_button_layer: i32,
    sys_buttons: Vec<SysButtonDto>,
    clickable_map: Option<ClickableMapDto>,
    layers: Vec<LayerDto>,
    events: Vec<EventDto>,
    gallery_stats: Option<GlobalProgressStats>,
}

impl SnapshotDto {
    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: msg.into(),
            suspend_kind: "error".into(),
            wait_ms: 0,
            wait_skippable: false,
            click_timeout_ms: -1,
            script_name: String::new(),
            pc: 0,
            window_title: String::new(),
            in_rclick: false,
            in_gameplay: false,
            in_reading: false,
            is_pre_title: false,
            is_fullscreen_ui: true,
            screen_mode: 0,
            effects_enabled: true,
            instant_text: false,
            text_speed_ms: 40,
            auto_speed: 200,
            skip_all: false,
            auto_mode: false,
            skip_mode: false,
            msgbox_hidden: false,
            right_click_enabled: false,
            message_text: String::new(),
            message_voice: String::new(),
            message_id: 0,
            message_is_read: false,
            message_win_visible: false,
            message_rect: [46, 398, 714, 190],
            choices: Vec::new(),
            save_load_is_save: false,
            save_load_page: 0,
            save_load_allow_cancel: true,
            confirm_title: String::new(),
            confirm_message: String::new(),
            confirm_type: 0,
            ocm_cg_index: 0,
            ocm_cg_total: 0,
            sys_button_layer: -1,
            sys_buttons: Vec::new(),
            clickable_map: None,
            layers: Vec::new(),
            events: Vec::new(),
            gallery_stats: None,
        }
    }
}

#[derive(Serialize)]
struct BacklogEntryDto {
    index: usize,
    msg_id: usize,
    text: String,
    voice: String,
}

#[derive(Serialize)]
struct SaveSlotDto {
    slot: i32,
    kind: String,
    exists: bool,
    timestamp_unix: u64,
    script_name: String,
    summary_text: String,
    has_thumbnail: bool,
}

#[derive(Serialize)]
struct MemoryStatsDto {
    mounted: bool,
    texture_cache_bytes: usize,
    texture_cache_max_bytes: usize,
    texture_cache_entries: usize,
    cache_hits: u64,
    cache_misses: u64,
    cache_evictions: u64,
}

/// Godot 4.3 桥接核心节点（所有 `#[func]` 均带 Panic 防火墙与 Dirty Flags）
#[derive(GodotClass)]
#[class(base=Node)]
pub struct GdLcse10Engine {
    base: Base<Node>,
    vm: Option<Lcse10Vm>,
    save_manager: Option<SaveManager>,
    /// 上次同步给 Godot 的 14 槽位图像签名 `(rgb_lower, mask_lower)`，用于 Dirty Flags 增量推送
    last_layer_sigs: Vec<Option<(String, Option<String>)>>,
}

#[godot_api]
impl INode for GdLcse10Engine {
    fn init(base: Base<Node>) -> Self {
        Self {
            base,
            vm: None,
            save_manager: None,
            last_layer_sigs: vec![None; FIXED_LAYER_COUNT],
        }
    }
}

#[godot_api]
impl GdLcse10Engine {
    /// 零打开大归档预检指定目录是否包含 BYOA 全部必需资产
    #[func]
    fn probe_assets_json(&self, root_dir: GString) -> GString {
        guard_json(|| {
            let dir = root_dir.to_string();
            let report = Vfs::probe_required_assets(Path::new(&dir));
            let dto = ProbeReportDto {
                complete: report.is_complete(),
                missing_files: report.missing_files,
                bgm_count: report.bgm_count,
                font_path: report
                    .font_path
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            };
            to_gstring_json(&dto)
        })
    }

    /// 挂载只读游戏资产目录与可写存档目录，冷启动至首个挂起点并返回增量快照 JSON
    #[func]
    fn mount_game(&mut self, root_dir: GString, save_dir: GString) -> GString {
        guard_json(|| {
            let root = root_dir.to_string();
            let save = save_dir.to_string();
            let vfs = match Vfs::open(&root) {
                Ok(v) => Arc::new(v),
                Err(e) => return to_gstring_json(&SnapshotDto::err(format!("挂载 VFS 失败: {e}"))),
            };
            let mgr = match SaveManager::new(&save) {
                Ok(m) => m,
                Err(e) => {
                    return to_gstring_json(&SnapshotDto::err(format!("初始化存档目录失败: {e}")))
                }
            };
            let mut vm = match Lcse10Vm::new(vfs, Some(mgr.clone())) {
                Ok(v) => v,
                Err(e) => return to_gstring_json(&SnapshotDto::err(format!("初始化 VM 失败: {e}"))),
            };
            // 控制 Rust 纹理 LRU 上限为 32 MiB（严格低于 128 MiB 红线，确保全应用 Peak RSS <= 256 MiB）
            vm.set_texture_cache_max_bytes(32 * 1024 * 1024);
            if let Err(e) = vm.step_until_suspend(MAX_VM_STEPS) {
                return to_gstring_json(&SnapshotDto::err(format!("冷启动步进失败: {e}")));
            }
            self.last_layer_sigs = vec![None; FIXED_LAYER_COUNT];
            self.save_manager = Some(mgr);
            self.vm = Some(vm);
            self.build_snapshot_json(true)
        })
    }

    /// 获取已挂载的外置中文字体绝对路径（`WenQuanYi_CNJP.ttf`）
    #[func]
    fn get_font_path(&self) -> GString {
        guard_gstring(|| {
            self.vm
                .as_ref()
                .and_then(|vm| vm.vfs().font_path())
                .map(|p| GString::from(p.to_string_lossy().as_ref()))
                .unwrap_or_default()
        })
    }

    /// 获取当前完整状态快照（不推进 VM，供回前台重绘等场景调用）
    #[func]
    fn get_snapshot_json(&mut self, force_dirty: bool) -> GString {
        guard_json(|| {
            if force_dirty {
                self.last_layer_sigs.fill(None);
            }
            self.build_snapshot_json(force_dirty)
        })
    }

    /// 玩家单击推进（`WaitTime`/`WaitClick`/`WaitMessage`，并自动退出 Auto/Skip）
    #[func]
    fn advance_click(&mut self) -> GString {
        guard_json(|| self.mutate_and_step(|vm| vm.advance_click()))
    }

    /// 供 Auto / Skip 定时器自动推进（不关闭 Auto/Skip 状态）
    #[func]
    fn advance_automated(&mut self) -> GString {
        guard_json(|| {
            self.mutate_and_step(|vm| {
                let _ = vm.advance_automated()?;
                Ok(())
            })
        })
    }

    /// 响应 `SC 79` 文本选择支（由 Godot ≥44pt 按钮覆盖层调用）
    #[func]
    fn choose(&mut self, choice_idx: i32) -> GString {
        guard_json(|| self.mutate_and_step(|vm| vm.choose(choice_idx.max(0) as usize)))
    }

    /// 点击可点击热区第 `item_idx` 项
    #[func]
    fn click_map_item(&mut self, item_idx: i32) -> GString {
        guard_json(|| self.mutate_and_step(|vm| vm.click_map_item(item_idx.max(0) as usize)))
    }

    /// 按 `800×600` 逻辑坐标点击热区
    #[func]
    fn click_map_at(&mut self, x: i32, y: i32) -> GString {
        guard_json(|| {
            self.mutate_and_step(|vm| {
                let _ = vm.click_map_at(x, y)?;
                Ok(())
            })
        })
    }

    /// 查询 `800×600` 逻辑坐标命中的启用热区索引（未命中返回 `-1`）
    #[func]
    fn hit_test_map(&self, x: i32, y: i32) -> i32 {
        match catch_unwind(AssertUnwindSafe(|| {
            self.vm
                .as_ref()
                .and_then(|vm| vm.hit_test_clickable_map(x, y))
                .map(|i| i as i32)
                .unwrap_or(-1)
        })) {
            Ok(v) => v,
            Err(_) => {
                godot_error!("[lcse10_godot] hit_test_map panic caught");
                -1
            }
        }
    }

    /// 取消当前可点击热区或存读档页面（右键/双指返回）
    #[func]
    fn cancel_map(&mut self) -> GString {
        guard_json(|| self.mutate_and_step(|vm| vm.cancel_clickable_map()))
    }

    /// 响应 `SC 99` 存读档界面动作（`0..19` 当前页行、`20` 下一页、`21` 上一页、`22` 返回、`-1` 取消）
    #[func]
    fn save_load_select(&mut self, action_idx: i32) -> GString {
        guard_json(|| self.mutate_and_step(|vm| vm.save_load_select(action_idx)))
    }

    /// 响应 `SC 77` 确认/提示弹窗
    #[func]
    fn respond_confirm(&mut self, confirmed: bool) -> GString {
        guard_json(|| self.mutate_and_step(|vm| vm.respond_confirm(confirmed)))
    }

    /// 呼出 `RCLICK` 系统设置菜单（挂起主舞台）
    #[func]
    fn open_rclick_menu(&mut self) -> GString {
        guard_json(|| {
            self.mutate_and_step(|vm| {
                let _ = vm.open_rclick_menu()?;
                Ok(())
            })
        })
    }

    /// 触发原生 HUD 系统按钮（`0=隐框`, `1=快进`, `2=履历`, `3=自动`, `4=重播语音`）
    #[func]
    fn trigger_sys_button(&mut self, btn_id: i32) -> GString {
        guard_json(|| {
            self.mutate_and_step(|vm| {
                let _ = vm.trigger_sys_button(btn_id.max(0) as usize)?;
                Ok(())
            })
        })
    }

    /// 切换隐藏消息框
    #[func]
    fn toggle_hide_msgbox(&mut self) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                vm.toggle_hide_msgbox();
                Ok(())
            })
        })
    }

    /// 切换自动播放模式
    #[func]
    fn toggle_auto_mode(&mut self) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                vm.toggle_auto_mode();
                Ok(())
            })
        })
    }

    /// 切换快进模式
    #[func]
    fn toggle_skip_mode(&mut self) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                vm.toggle_skip_mode();
                Ok(())
            })
        })
    }

    /// 呼出履历模态页面（单指上滑/侧栏 Log）
    #[func]
    fn enter_backlog(&mut self) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                vm.enter_backlog_modal();
                Ok(())
            })
        })
    }

    /// 关闭履历模态页面，无损恢复原阅读挂起态
    #[func]
    fn close_backlog(&mut self) -> GString {
        guard_json(|| {
            if let Some(vm) = self.vm.as_mut() {
                vm.close_backlog();
                if *vm.suspend_state() == VmSuspend::Running {
                    if let Err(e) = vm.step_until_suspend(MAX_VM_STEPS) {
                        return to_gstring_json(&SnapshotDto::err(format!("退出履历步进失败: {e}")));
                    }
                }
            }
            self.build_snapshot_json(false)
        })
    }

    /// 获取全部履历条目的 JSON 列表
    #[func]
    fn get_backlog_json(&self) -> GString {
        guard_json(|| {
            let Some(vm) = &self.vm else {
                return GString::from("[]");
            };
            let list: Vec<BacklogEntryDto> = vm
                .backlog()
                .iter()
                .enumerate()
                .map(|(index, e)| BacklogEntryDto {
                    index,
                    msg_id: e.msg_id,
                    text: e.text.clone(),
                    voice: e.voice.clone().unwrap_or_default(),
                })
                .collect();
            to_gstring_json(&list)
        })
    }

    /// 重播主消息窗上一条语音（`SC 112`）
    #[func]
    fn replay_last_voice(&mut self) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                let _ = vm.replay_last_voice();
                Ok(())
            })
        })
    }

    /// 重播指定履历索引的历史语音
    #[func]
    fn replay_backlog_voice(&mut self, index: i32) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                let _ = vm.replay_backlog_voice(index.max(0) as usize);
                Ok(())
            })
        })
    }

    /// 获取指定页（`0..4`，每页 20 格）或全部 100 格（`page < 0`）常规存档摘要 JSON
    #[func]
    fn list_save_slots_json(&self, page: i32) -> GString {
        guard_json(|| {
            let Some(mgr) = &self.save_manager else {
                return GString::from("[]");
            };
            let items: Vec<SaveSlotSummary> = if page < 0 {
                mgr.list_normal_summaries()
            } else {
                mgr.list_page_summaries(page as usize)
            };
            let dtos: Vec<SaveSlotDto> = items
                .into_iter()
                .map(|s| {
                    let slot = match s.kind {
                        SaveSlotKind::Normal(i) => i as i32,
                        SaveSlotKind::Quick => -1,
                        SaveSlotKind::Auto => -2,
                    };
                    SaveSlotDto {
                        slot,
                        kind: "normal".into(),
                        exists: s.exists,
                        timestamp_unix: s.timestamp_unix,
                        script_name: s.script_name,
                        summary_text: s.summary_text,
                        has_thumbnail: s.thumbnail_png_bytes.is_some(),
                    }
                })
                .collect();
            to_gstring_json(&dtos)
        })
    }

    /// 获取特殊槽位（QSave 与 AutoSave）摘要 JSON
    #[func]
    fn get_special_slots_json(&self) -> GString {
        guard_json(|| {
            let Some(mgr) = &self.save_manager else {
                return GString::from("[]");
            };
            let list = [
                ("quick", -1, mgr.read_slot_summary(SaveSlotKind::Quick)),
                ("auto", -2, mgr.read_slot_summary(SaveSlotKind::Auto)),
            ];
            let dtos: Vec<SaveSlotDto> = list
                .into_iter()
                .map(|(k, slot, s)| SaveSlotDto {
                    slot,
                    kind: k.into(),
                    exists: s.exists,
                    timestamp_unix: s.timestamp_unix,
                    script_name: s.script_name,
                    summary_text: s.summary_text,
                    has_thumbnail: s.thumbnail_png_bytes.is_some(),
                })
                .collect();
            to_gstring_json(&dtos)
        })
    }

    /// 读取指定常规槽位保存的 `160×120` PNG 缩略图字节（无缩略图返回空数组）
    #[func]
    fn get_slot_thumbnail_png(&self, slot_idx: i32) -> PackedByteArray {
        match catch_unwind(AssertUnwindSafe(|| {
            let Some(mgr) = &self.save_manager else {
                return PackedByteArray::new();
            };
            let kind = match slot_idx {
                -1 => SaveSlotKind::Quick,
                -2 => SaveSlotKind::Auto,
                n if n >= 0 => SaveSlotKind::Normal(n as usize),
                _ => return PackedByteArray::new(),
            };
            let summary = mgr.read_slot_summary(kind);
            match summary.thumbnail_png_bytes {
                Some(bytes) => PackedByteArray::from(bytes.as_slice()),
                None => PackedByteArray::new(),
            }
        })) {
            Ok(arr) => arr,
            Err(_) => {
                godot_error!("[lcse10_godot] get_slot_thumbnail_png panic caught");
                PackedByteArray::new()
            }
        }
    }

    /// 直接保存常规槽位（携带表现层抓取的 `160×120` PNG 缩略图，执行原子写盘）
    #[func]
    fn direct_save_slot(&mut self, slot_idx: i32, thumb_png: PackedByteArray) -> GString {
        guard_json(|| {
            let thumb = if thumb_png.is_empty() {
                None
            } else {
                Some(thumb_png.as_slice().to_vec())
            };
            self.mutate_no_step(|vm| {
                let _ = vm.save_to_slot(SaveSlotKind::Normal(slot_idx.max(0) as usize), thumb)?;
                Ok(())
            })
        })
    }

    /// 直接读取常规槽位并无损恢复完整舞台与子脚本调用栈
    #[func]
    fn direct_load_slot(&mut self, slot_idx: i32) -> GString {
        guard_json(|| {
            self.last_layer_sigs.fill(None);
            self.mutate_no_step(|vm| vm.load_from_slot(SaveSlotKind::Normal(slot_idx.max(0) as usize)))
        })
    }

    /// 移动端侧栏一键快存（独立 `qsave.json`）
    #[func]
    fn quick_save(&mut self, thumb_png: PackedByteArray) -> GString {
        guard_json(|| {
            let thumb = if thumb_png.is_empty() {
                None
            } else {
                Some(thumb_png.as_slice().to_vec())
            };
            self.mutate_no_step(|vm| {
                let _ = vm.quick_save(thumb)?;
                Ok(())
            })
        })
    }

    /// 移动端侧栏一键快读
    #[func]
    fn quick_load(&mut self) -> GString {
        guard_json(|| {
            self.last_layer_sigs.fill(None);
            self.mutate_no_step(|vm| vm.quick_load())
        })
    }

    /// 自动保活存档（标题页/鉴赏页自动忽略，严禁覆写主线自动存档）
    #[func]
    fn auto_save(&mut self, thumb_png: PackedByteArray) -> GString {
        guard_json(|| {
            let thumb = if thumb_png.is_empty() {
                None
            } else {
                Some(thumb_png.as_slice().to_vec())
            };
            self.mutate_no_step(|vm| {
                let _ = vm.auto_save(thumb)?;
                Ok(())
            })
        })
    }

    /// 读取自动保活存档
    #[func]
    fn load_auto_save(&mut self) -> GString {
        guard_json(|| {
            self.last_layer_sigs.fill(None);
            self.mutate_no_step(|vm| vm.load_auto_save())
        })
    }

    /// 一键全鉴赏解锁（立现 6 键标题 + 767 CG + 63 H 回想）
    #[func]
    fn unlock_all_gallery(&mut self) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                let _ = vm.unlock_all_gallery()?;
                Ok(())
            })
        })
    }

    /// 一键重置鉴赏与已读进度（保留音量/字速/透明设置，不影响手动存档）
    #[func]
    fn reset_gallery(&mut self) -> GString {
        guard_json(|| {
            self.mutate_no_step(|vm| {
                let _ = vm.reset_gallery_and_read()?;
                Ok(())
            })
        })
    }

    /// 安全返回标题（用于移动端「结束游戏」按钮，严禁 `exit(0)`）
    #[func]
    fn return_to_title(&mut self) -> GString {
        guard_json(|| {
            self.last_layer_sigs.fill(None);
            self.mutate_and_step(|vm| vm.return_to_title_safe())
        })
    }

    /// 切后台保活：自动保活 AutoSave + 排空非活跃 RGBA 纹理缓存（防 iOS 3GB Jetsam）
    #[func]
    fn on_app_paused(&mut self, thumb_png: PackedByteArray) -> GString {
        guard_json(|| {
            let Some(vm) = self.vm.as_mut() else {
                return GString::from("{\"ok\":false}");
            };
            let thumb = if thumb_png.is_empty() {
                None
            } else {
                Some(thumb_png.as_slice().to_vec())
            };
            let saved = vm.auto_save(thumb).ok().flatten().is_some();
            let freed_bytes = vm.purge_background_textures();
            let current_bytes = vm.texture_cache_mut().current_bytes();
            GString::from(
                format!(
                    "{{\"ok\":true,\"auto_saved\":{saved},\"freed_bytes\":{freed_bytes},\"remaining_bytes\":{current_bytes}}}"
                )
                .as_str(),
            )
        })
    }

    /// 纯 CPU 合成当前纯净剧情主舞台的 160x120 PNG 缩略图（零 SubViewport / 零 GPU 回读）
    #[func]
    fn render_stage_thumbnail_png(&mut self) -> PackedByteArray {
        match catch_unwind(AssertUnwindSafe(|| {
            let Some(vm) = self.vm.as_mut() else {
                return PackedByteArray::new();
            };
            let bytes = vm.render_stage_thumbnail_png(160, 120);
            PackedByteArray::from(bytes.as_slice())
        })) {
            Ok(b) => b,
            Err(_) => {
                godot_error!("[lcse10_godot] render_stage_thumbnail_png panic caught");
                PackedByteArray::new()
            }
        }
    }

    /// 纯 CPU 合成本轮转场前的旧帧 RGBA（供 Crossfade / 5 规则图 Shader 使用，彻底零 GPU 回读）
    #[func]
    fn render_transition_prev_rgba(&mut self, width: i32, height: i32) -> Dictionary {
        match catch_unwind(AssertUnwindSafe(|| {
            let mut dict = Dictionary::new();
            let Some(vm) = self.vm.as_mut() else {
                dict.set("ok", false);
                return dict;
            };
            let w = width.clamp(64, 800) as u32;
            let h = height.clamp(48, 600) as u32;
            if let Some(img) = vm.render_transition_prev_rgba(w, h) {
                dict.set("ok", true);
                dict.set("width", img.width as i32);
                dict.set("height", img.height as i32);
                dict.set("data", PackedByteArray::from(img.pixels.as_slice()));
            } else {
                dict.set("ok", false);
            }
            dict
        })) {
            Ok(d) => d,
            Err(_) => {
                godot_error!("[lcse10_godot] render_transition_prev_rgba panic caught");
                Dictionary::new()
            }
        }
    }

    /// 提取指定图层经 Rust 内存预合成（RGB + 反相灰度 Mask 异尺安全合成）后的扁平 RGBA8 像素
    #[func]
    fn fetch_layer_rgba(&mut self, layer_idx: i32) -> Dictionary {
        match catch_unwind(AssertUnwindSafe(|| {
            let mut dict = Dictionary::new();
            let Some(vm) = self.vm.as_mut() else {
                dict.set("ok", false);
                return dict;
            };
            match vm.composite_layer(layer_idx.max(0) as usize) {
                Ok(Some(img)) => {
                    dict.set("ok", true);
                    dict.set("width", img.width as i32);
                    dict.set("height", img.height as i32);
                    dict.set("data", PackedByteArray::from(img.pixels.as_slice()));
                }
                Ok(None) => {
                    dict.set("ok", false);
                }
                Err(e) => {
                    godot_error!("[lcse10_godot] fetch_layer_rgba({layer_idx}) error: {e}");
                    dict.set("ok", false);
                }
            }
            dict
        })) {
            Ok(d) => d,
            Err(_) => {
                godot_error!("[lcse10_godot] fetch_layer_rgba panic caught");
                Dictionary::new()
            }
        }
    }

    /// 提取规则渐变遮罩图（`aa`/`bb`/`dd`/`ee`/`dd2`）为 8-bit 灰度 L8 像素供 Shader `sampler2D` 采样
    #[func]
    fn fetch_rule_mask_l8(&self, mask_name: GString) -> Dictionary {
        match catch_unwind(AssertUnwindSafe(|| {
            let mut dict = Dictionary::new();
            let Some(vm) = self.vm.as_ref() else {
                dict.set("ok", false);
                return dict;
            };
            let name = mask_name.to_string();
            let Ok(raw) = vm.vfs().read_image_raw(&name) else {
                dict.set("ok", false);
                return dict;
            };
            match decode_png_gray(&name, &raw) {
                Ok(gray) => {
                    dict.set("ok", true);
                    dict.set("width", gray.width as i32);
                    dict.set("height", gray.height as i32);
                    dict.set("data", PackedByteArray::from(gray.luma.as_slice()));
                }
                Err(e) => {
                    godot_error!("[lcse10_godot] fetch_rule_mask_l8({name}) error: {e}");
                    dict.set("ok", false);
                }
            }
            dict
        })) {
            Ok(d) => d,
            Err(_) => {
                godot_error!("[lcse10_godot] fetch_rule_mask_l8 panic caught");
                Dictionary::new()
            }
        }
    }

    /// 通过定位读 VFS 直接读取 OGG Vorbis 音频字节（零 `memmap2`、零子进程）
    #[func]
    fn fetch_audio_ogg(&self, is_bgm: bool, name: GString) -> PackedByteArray {
        match catch_unwind(AssertUnwindSafe(|| {
            let Some(vm) = self.vm.as_ref() else {
                return PackedByteArray::new();
            };
            let n = name.to_string();
            match vm.read_audio_ogg(is_bgm, &n) {
                Ok(bytes) => PackedByteArray::from(bytes.as_slice()),
                Err(e) => {
                    godot_error!("[lcse10_godot] fetch_audio_ogg(bgm={is_bgm}, {n}) error: {e}");
                    PackedByteArray::new()
                }
            }
        })) {
            Ok(arr) => arr,
            Err(_) => {
                godot_error!("[lcse10_godot] fetch_audio_ogg panic caught");
                PackedByteArray::new()
            }
        }
    }

    /// 返回当前 Rust 侧纹理 LRU 缓存精确 RGBA 内存统计（供压测与水位监控）
    #[func]
    fn get_memory_stats_json(&mut self) -> GString {
        guard_json(|| {
            let Some(vm) = self.vm.as_mut() else {
                return to_gstring_json(&MemoryStatsDto {
                    mounted: false,
                    texture_cache_bytes: 0,
                    texture_cache_max_bytes: 0,
                    texture_cache_entries: 0,
                    cache_hits: 0,
                    cache_misses: 0,
                    cache_evictions: 0,
                });
            };
            let cache = vm.texture_cache_mut();
            let (hits, misses, evictions) = cache.stats();
            let dto = MemoryStatsDto {
                mounted: true,
                texture_cache_bytes: cache.current_bytes(),
                texture_cache_max_bytes: cache.max_bytes(),
                texture_cache_entries: cache.len(),
                cache_hits: hits,
                cache_misses: misses,
                cache_evictions: evictions,
            };
            to_gstring_json(&dto)
        })
    }
}

impl GdLcse10Engine {
    fn mutate_and_step<F>(&mut self, f: F) -> GString
    where
        F: FnOnce(&mut Lcse10Vm) -> lcse10_core::Result<()>,
    {
        let Some(vm) = self.vm.as_mut() else {
            return to_gstring_json(&SnapshotDto::err("引擎尚未挂载"));
        };
        if let Err(e) = f(vm) {
            return to_gstring_json(&SnapshotDto::err(e.to_string()));
        }
        if let Err(e) = vm.step_until_suspend(MAX_VM_STEPS) {
            return to_gstring_json(&SnapshotDto::err(e.to_string()));
        }
        self.build_snapshot_json(false)
    }

    fn mutate_no_step<F>(&mut self, f: F) -> GString
    where
        F: FnOnce(&mut Lcse10Vm) -> lcse10_core::Result<()>,
    {
        let Some(vm) = self.vm.as_mut() else {
            return to_gstring_json(&SnapshotDto::err("引擎尚未挂载"));
        };
        if let Err(e) = f(vm) {
            return to_gstring_json(&SnapshotDto::err(e.to_string()));
        }
        self.build_snapshot_json(false)
    }

    fn build_snapshot_json(&mut self, force_dirty: bool) -> GString {
        let Some(vm) = self.vm.as_mut() else {
            return to_gstring_json(&SnapshotDto::err("引擎尚未挂载"));
        };

        let raw_events = vm.drain_events();
        let mut cleared_layers = [false; FIXED_LAYER_COUNT];
        let mut stage_reset = false;
        let mut events = Vec::with_capacity(raw_events.len());
        for ev in raw_events {
            match ev {
                VmEvent::WindowTitleChanged(title) => events.push(EventDto::WindowTitle { title }),
                VmEvent::Transition(kind) => match kind {
                    TransitionKind::Instant => events.push(EventDto::Transition {
                        mode: "instant".into(),
                        speed: 0,
                        skippable: true,
                        rule_mask_name: None,
                    }),
                    TransitionKind::Crossfade { speed, skippable } => {
                        events.push(EventDto::Transition {
                            mode: "crossfade".into(),
                            speed,
                            skippable,
                            rule_mask_name: None,
                        })
                    }
                    TransitionKind::RuleMask {
                        speed,
                        rule_mask_name,
                        skippable,
                        ..
                    } => events.push(EventDto::Transition {
                        mode: "rule_mask".into(),
                        speed,
                        skippable,
                        rule_mask_name,
                    }),
                },
                VmEvent::LayerCleared(layer) => {
                    if layer < FIXED_LAYER_COUNT {
                        cleared_layers[layer] = true;
                        self.last_layer_sigs[layer] = None;
                    }
                    events.push(EventDto::LayerCleared { layer });
                }
                VmEvent::StageReset => {
                    stage_reset = true;
                    self.last_layer_sigs.fill(None);
                    events.push(EventDto::StageReset);
                }
                VmEvent::AudioPlay {
                    channel,
                    name,
                    is_loop,
                    is_bgm,
                } => events.push(EventDto::AudioPlay {
                    channel,
                    name,
                    is_loop,
                    is_bgm,
                }),
                VmEvent::AudioStop { channel } => events.push(EventDto::AudioStop { channel }),
                VmEvent::AudioFadeOut { channel, ms } => {
                    events.push(EventDto::AudioFadeOut { channel, ms })
                }
                VmEvent::AudioVolumeChanged {
                    channel,
                    volume,
                    db,
                } => events.push(EventDto::AudioVolume {
                    channel,
                    volume,
                    db,
                }),
                VmEvent::AudioPanChanged { channel, pan } => {
                    events.push(EventDto::AudioPan { channel, pan })
                }
                VmEvent::ScreenModeChanged { mode } => {
                    events.push(EventDto::ScreenModeChanged { mode })
                }
                VmEvent::HideMessageBoxChanged(hidden) => {
                    events.push(EventDto::HideMessageBox { hidden })
                }
                VmEvent::AutoModeChanged(enabled) => events.push(EventDto::AutoMode { enabled }),
                VmEvent::SkipModeChanged(enabled) => events.push(EventDto::SkipMode { enabled }),
                VmEvent::BacklogUpdated => events.push(EventDto::BacklogUpdated),
                VmEvent::SaveSlotsChanged => events.push(EventDto::SaveSlotsChanged),
                VmEvent::RequestExitGame => events.push(EventDto::RequestExitGame),
                VmEvent::DiagnosticWarning(message) => events.push(EventDto::Warning { message }),
                VmEvent::MessageUpdated { .. } => {}
            }
        }

        // 计算固定 14 槽位增量 Dirty Flags
        let mut layers = Vec::with_capacity(FIXED_LAYER_COUNT);
        let stage = vm.stage();
        for idx in 0..FIXED_LAYER_COUNT {
            if let Some(slot) = stage.layers.get(idx) {
                let mask_name = slot
                    .mask_binding
                    .and_then(|m_idx| stage.masks.get(m_idx).cloned().flatten())
                    .map(|s| s.to_ascii_lowercase());
                let sig = slot
                    .image_name
                    .as_ref()
                    .map(|rgb| (rgb.to_ascii_lowercase(), mask_name));
                let has_image = sig.is_some();
                let changed = force_dirty || stage_reset || self.last_layer_sigs[idx] != sig;
                let cleared = stage_reset || cleared_layers[idx] || (!has_image && self.last_layer_sigs[idx].is_some());
                self.last_layer_sigs[idx] = sig;

                layers.push(LayerDto {
                    index: idx,
                    visible: slot.visible && has_image,
                    has_image,
                    texture_dirty: changed && has_image,
                    cleared,
                    x: slot.x,
                    y: slot.y,
                    src_x: slot.src_x,
                    src_y: slot.src_y,
                    src_w: slot.src_w,
                    src_h: slot.src_h,
                    is_message_box_layer: slot.is_message_box_layer,
                });
            } else {
                let cleared = self.last_layer_sigs[idx].is_some() || cleared_layers[idx];
                self.last_layer_sigs[idx] = None;
                layers.push(LayerDto {
                    index: idx,
                    visible: false,
                    has_image: false,
                    texture_dirty: false,
                    cleared,
                    x: 0,
                    y: 0,
                    src_x: 0,
                    src_y: 0,
                    src_w: -1,
                    src_h: -1,
                    is_message_box_layer: false,
                });
            }
        }

        // 解包挂起态
        let (
            suspend_kind,
            wait_ms,
            wait_skippable,
            click_timeout_ms,
            mut msg_text,
            msg_voice,
            msg_id,
            msg_is_read,
            choices,
            sl_is_save,
            sl_page,
            sl_allow_cancel,
            confirm_title,
            confirm_message,
            confirm_type,
        ) = match vm.suspend_state() {
            VmSuspend::Running => (
                "running",
                0,
                false,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                false,
                0,
                true,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::WaitTime { ms, skippable } => (
                "wait_time",
                *ms,
                *skippable,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                false,
                0,
                true,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::WaitClick { timeout_ms } => (
                "wait_click",
                0,
                true,
                timeout_ms.map(|v| v as i32).unwrap_or(-1),
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                false,
                0,
                true,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::WaitMessage {
                text,
                voice,
                msg_id,
                is_read,
                ..
            } => (
                "wait_message",
                0,
                true,
                -1,
                text.clone(),
                voice.clone().unwrap_or_default(),
                *msg_id,
                *is_read,
                Vec::new(),
                false,
                0,
                true,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::WaitChoice { choices, .. } => (
                "wait_choice",
                0,
                false,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                choices.clone(),
                false,
                0,
                false,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::WaitClickableMap { allow_cancel } => (
                "wait_clickable_map",
                0,
                false,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                false,
                0,
                *allow_cancel,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::WaitSaveLoad {
                is_save_mode,
                page,
                allow_cancel,
            } => (
                "wait_save_load",
                0,
                false,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                *is_save_mode,
                *page,
                *allow_cancel,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::WaitConfirmDialog {
                title,
                message,
                dialog_type,
            } => (
                "wait_confirm",
                0,
                false,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                false,
                0,
                false,
                title.clone(),
                message.clone(),
                *dialog_type,
            ),
            VmSuspend::WaitBacklog => (
                "wait_backlog",
                0,
                false,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                false,
                0,
                true,
                String::new(),
                String::new(),
                0,
            ),
            VmSuspend::Halted => (
                "halted",
                0,
                false,
                -1,
                String::new(),
                String::new(),
                0,
                false,
                Vec::new(),
                false,
                0,
                false,
                String::new(),
                String::new(),
                0,
            ),
        };

        let (msg_win_visible, msg_rect) = stage
            .text_windows
            .first()
            .map(|tw| {
                if msg_text.is_empty() && !tw.current_text.is_empty() {
                    msg_text = tw.current_text.clone();
                }
                (tw.visible, tw.rect)
            })
            .unwrap_or((false, [46, 398, 714, 190]));

        let (ocm_cg_index, ocm_cg_total) = vm.current_ocm_cg_counter().unwrap_or((0, 0));

        let sys_buttons = stage
            .sys_buttons
            .iter()
            .filter(|b| !b.script_name.is_empty())
            .map(|b| SysButtonDto {
                id: b.id,
                dx: b.dx,
                dy: b.dy,
                sx: b.sx,
                sy: b.sy,
                w: b.w,
                h: b.h,
                visible: b.visible,
                enabled: b.enabled,
                script_name: b.script_name.clone(),
            })
            .collect();

        let clickable_map = stage.clickable_map.as_ref().map(|m| ClickableMapDto {
            chip_layer: m.chip_layer,
            items: m
                .items
                .iter()
                .map(|it| ClickableItemDto {
                    index: it.index,
                    dx: it.dx,
                    dy: it.dy,
                    sx: it.sx,
                    sy: it.sy,
                    w: it.w,
                    h: it.h,
                    enabled: it.enabled,
                })
                .collect(),
        });

        let dto = SnapshotDto {
            ok: true,
            error: String::new(),
            suspend_kind: suspend_kind.into(),
            wait_ms,
            wait_skippable,
            click_timeout_ms,
            script_name: vm.current_script().to_string(),
            pc: vm.pc(),
            window_title: vm.window_title().to_string(),
            in_rclick: vm.is_in_rclick(),
            in_gameplay: vm.is_in_gameplay(),
            in_reading: vm.is_in_story_reading(),
            is_pre_title: vm.is_pre_title(),
            is_fullscreen_ui: vm.is_fullscreen_ui_mode(),
            screen_mode: vm.common_int(0),
            effects_enabled: vm.common_int(1) != 0,
            instant_text: vm.common_int(2) != 0,
            text_speed_ms: vm.common_int(14),
            auto_speed: vm.common_int(3),
            skip_all: vm.common_int(4) != 0,
            auto_mode: vm.auto_mode(),
            skip_mode: vm.skip_mode(),
            msgbox_hidden: stage.msgbox_hidden,
            right_click_enabled: vm.right_click_enabled(),
            message_text: msg_text,
            message_voice: msg_voice,
            message_id: msg_id,
            message_is_read: msg_is_read,
            message_win_visible: msg_win_visible,
            message_rect: msg_rect,
            choices,
            save_load_is_save: sl_is_save,
            save_load_page: sl_page,
            save_load_allow_cancel: sl_allow_cancel,
            confirm_title,
            confirm_message,
            confirm_type,
            ocm_cg_index,
            ocm_cg_total,
            sys_button_layer: stage.sys_button_layer.map(|v| v as i32).unwrap_or(-1),
            sys_buttons,
            clickable_map,
            layers,
            events,
            gallery_stats: Some(vm.gallery_stats()),
        };
        to_gstring_json(&dto)
    }
}

fn to_gstring_json<T: Serialize>(value: &T) -> GString {
    match serde_json::to_string(value) {
        Ok(s) => GString::from(s.as_str()),
        Err(e) => {
            godot_error!("[lcse10_godot] JSON 序列化失败: {e}");
            GString::from("{\"ok\":false,\"error\":\"json_serialize_failed\"}")
        }
    }
}

fn guard_json<F: FnOnce() -> GString>(f: F) -> GString {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(_) => {
            godot_error!("[lcse10_godot] Rust panic intercepted at GDExtension boundary");
            GString::from("{\"ok\":false,\"error\":\"rust_panic_intercepted\"}")
        }
    }
}

fn guard_gstring<F: FnOnce() -> GString>(f: F) -> GString {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(_) => {
            godot_error!("[lcse10_godot] Rust panic intercepted at GDExtension boundary");
            GString::new()
        }
    }
}
