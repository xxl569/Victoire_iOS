//! 持久化存档系统（100 格常规槽 + 独立 QSave + 独立 AutoSave + 全局进度与全解锁/重置）
//!
//! 严格遵守师父架构红线 #5：
//! - 保留完整 100 格常规槽编号（`0..99`）+ 独立 `QSave` + 独立 `AutoSave`（与 0..99 物理隔离）；
//! - 独立 JSON 存档落盘严格执行 **「写 `.tmp` → `fsync` → 原子 `rename`」**，彻底杜绝断电/闪退写坏存档；
//! - 支持一键全鉴赏解锁（`COM[26]=1` + 767 张 CG `COM[31..=822]=1` + 63 个 H 回想 `COM[823..=885]=1`）与一键重置鉴赏/已读进度（保留玩家音量/字速/透明/画面模式配置，且绝不影响手动存档）；
//! - 存档不保存任何明文译文依赖，仅保存脚本名/PC/调用栈/变量快照，天然兼容未来日文原版封包跨语种互通。

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{LcseError, Result};

/// 当前存档格式版本号
pub const SAVE_FORMAT_VERSION: u32 = 1;
/// 原版常规存读档总格数（5 页 × 20 格）
pub const NORMAL_SAVE_SLOT_COUNT: usize = 100;
/// `NECEMEM` 实证 `common_int` 长度
pub const COMMON_INT_COUNT: usize = 888;
/// `NECEMEM` 实证 `common_bool` 长度（精准对应全剧本 30,598 条 `SC 44`）
pub const COMMON_BOOL_COUNT: usize = 30_598;

/// CG 标志区在 `COM` 中的闭区间范围（对应 92 组 / 767 张 CG）
pub const COM_CG_START: usize = 31;
pub const COM_CG_END_INCLUSIVE: usize = 822;
/// H 回想标志区在 `COM` 中的闭区间范围（63 幕 H 回想）
pub const COM_SCENE_START: usize = 823;
pub const COM_SCENE_END_INCLUSIVE: usize = 885;

/// 槽位类别（常规 0..99 与移动端增强槽物理隔离）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SaveSlotKind {
    Normal(usize),
    Quick,
    Auto,
}

impl SaveSlotKind {
    /// 生成对应的独立存档文件名
    pub fn file_name(self) -> Result<String> {
        match self {
            Self::Normal(idx) if idx < NORMAL_SAVE_SLOT_COUNT => Ok(format!("slot_{idx:02}.json")),
            Self::Normal(idx) => Err(LcseError::SaveError(format!(
                "常规存档槽位越界: {idx} (允许 0..{})",
                NORMAL_SAVE_SLOT_COUNT - 1
            ))),
            Self::Quick => Ok("qsave.json".into()),
            Self::Auto => Ok("autosave.json".into()),
        }
    }
}

/// 全局持久化进度（对应原盘 `SAVE__.LCS` 的 `COM[0..888]` 与 `common_bool[0..30598]`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalProgress {
    pub version: u32,
    pub common_ints: Vec<i32>,
    /// 采用紧凑 0/1 字节或 bool 列表存储已读标记（JSON 序列化使用位图压缩以减小读写体积）
    #[serde(with = "bool_bitset_serde")]
    pub common_bools: Vec<bool>,
}

impl Default for GlobalProgress {
    fn default() -> Self {
        Self::new_defaults()
    }
}

impl GlobalProgress {
    /// 按 `INIT.SNX` 实证默认值构建全新全局进度
    pub fn new_defaults() -> Self {
        let mut common_ints = vec![0i32; COMMON_INT_COUNT];
        // 对齐 INIT.SNX 首次启动默认参数（并直接屏蔽桌面全屏询问 COM[25]=1）
        common_ints[0] = 0; // 画面模式：0 = 4:3 原比例居中
        common_ints[1] = 1; // 演出特效：ON
        common_ints[2] = 0; // 瞬间显字：OFF
        common_ints[3] = 200; // 自动播放速度：中档 200
        common_ints[4] = 0; // 快进范围：仅已读
        common_ints[5] = 42; // BGM 音量：默认 42 (6..60)
        for ch in 1..=8 {
            common_ints[5 + ch] = 100; // ch1..8 音量：默认 100
        }
        common_ints[14] = 40; // 文字速度：默认 40ms/字
        common_ints[15] = 5; // 对话框透明：默认 5 (_MainMsgMask6)
        // common_ints[16..=24] 默认 0（9 声道 Pan 居中）
        common_ints[25] = 1; // iOS 跳过首次全屏确认框
        common_ints[26] = 0; // 尚未通关（标题 3 项态）
        common_ints[28] = 42; // BGM 静音备份
        common_ints[29] = 100; // SE 静音备份
        common_ints[30] = 100; // Voice 静音备份
        common_ints[886] = 0; // 存读档默认页 0

        Self {
            version: SAVE_FORMAT_VERSION,
            common_ints,
            common_bools: vec![false; COMMON_BOOL_COUNT],
        }
    }

    /// 按 `NECEMEM` 尺寸规整数组长度，保证永不越界
    pub fn normalize(&mut self, n_common_int: usize, n_common_bool: usize) {
        if self.common_ints.len() < n_common_int {
            self.common_ints.resize(n_common_int, 0);
        }
        if self.common_bools.len() < n_common_bool {
            self.common_bools.resize(n_common_bool, false);
        }
    }

    /// 一键全鉴赏解锁：开启 6 键标题（`COM[26]=1`）+ 全 767 张 CG + 全 63 个 H 回想
    pub fn unlock_all_gallery(&mut self) {
        self.normalize(COMMON_INT_COUNT, COMMON_BOOL_COUNT);
        self.common_ints[26] = 1;
        self.common_ints[COM_CG_START..=COM_CG_END_INCLUSIVE].fill(1);
        self.common_ints[COM_SCENE_START..=COM_SCENE_END_INCLUSIVE].fill(1);
    }

    /// 一键重置鉴赏与已读进度（严格保留 `COM[0..25]`/`COM[28..30]` 玩家系统设置，不影响手动存档）
    pub fn reset_gallery_and_read(&mut self) {
        self.normalize(COMMON_INT_COUNT, COMMON_BOOL_COUNT);
        self.common_ints[26] = 0;
        self.common_ints[COM_CG_START..=COM_SCENE_END_INCLUSIVE].fill(0);
        self.common_bools.fill(false);
    }

    /// 统计当前已解锁的 CG 槽数、H 回想数与已读句数
    pub fn stats(&self) -> GlobalProgressStats {
        let cg_unlocked = self
            .common_ints
            .get(COM_CG_START..=COM_CG_END_INCLUSIVE)
            .map(|s| s.iter().filter(|&&v| v != 0).count())
            .unwrap_or(0);
        let scene_unlocked = self
            .common_ints
            .get(COM_SCENE_START..=COM_SCENE_END_INCLUSIVE)
            .map(|s| s.iter().filter(|&&v| v != 0).count())
            .unwrap_or(0);
        let read_messages = self.common_bools.iter().filter(|&&b| b).count();
        GlobalProgressStats {
            cleared: self.common_ints.get(26).copied().unwrap_or(0) != 0,
            cg_flags_unlocked: cg_unlocked,
            cg_flags_total: COM_CG_END_INCLUSIVE - COM_CG_START + 1,
            scenes_unlocked: scene_unlocked,
            scenes_total: COM_SCENE_END_INCLUSIVE - COM_SCENE_START + 1,
            read_messages,
            total_messages: self.common_bools.len(),
        }
    }
}

/// 全局鉴赏与已读统计摘要
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalProgressStats {
    pub cleared: bool,
    pub cg_flags_unlocked: usize,
    pub cg_flags_total: usize,
    pub scenes_unlocked: usize,
    pub scenes_total: usize,
    pub read_messages: usize,
    pub total_messages: usize,
}

/// 存档列表大卡片展示元数据（供 Godot 表现层分页渲染 ≥44pt 卡片，无需反序列化整个大快照）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSlotSummary {
    pub kind: SaveSlotKind,
    pub exists: bool,
    pub timestamp_unix: u64,
    pub script_name: String,
    pub summary_text: String,
    /// 可选 `160×120` 缩略图（PNG 字节流 base64 或由表现层渲染的 RGBA 预览图）
    pub thumbnail_png_bytes: Option<Vec<u8>>,
}

/// 完整单槽存档数据（与 `VmSnapshot` 强绑定）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSlotFile<S> {
    pub version: u32,
    pub kind: SaveSlotKind,
    pub timestamp_unix: u64,
    pub script_name: String,
    pub summary_text: String,
    pub thumbnail_png_bytes: Option<Vec<u8>>,
    pub snapshot: S,
}

/// 独立 JSON 存档管理器（所有落盘均执行 `.tmp` + `fsync` + 原子 `rename`）
#[derive(Debug, Clone)]
pub struct SaveManager {
    save_dir: PathBuf,
}

impl SaveManager {
    /// 绑定持久化存档目录（若目录不存在则自动创建）
    pub fn new(save_dir: impl AsRef<Path>) -> Result<Self> {
        let save_dir = save_dir.as_ref().to_path_buf();
        fs::create_dir_all(&save_dir)?;
        Ok(Self { save_dir })
    }

    /// 存档根目录
    pub fn save_dir(&self) -> &Path {
        &self.save_dir
    }

    /// 全局进度文件路径
    pub fn global_path(&self) -> PathBuf {
        self.save_dir.join("global.json")
    }

    /// 指定槽位文件路径
    pub fn slot_path(&self, kind: SaveSlotKind) -> Result<PathBuf> {
        Ok(self.save_dir.join(kind.file_name()?))
    }

    /// 读取全局进度（文件不存在时返回默认值）
    pub fn load_global(&self) -> Result<GlobalProgress> {
        let path = self.global_path();
        if !path.exists() {
            return Ok(GlobalProgress::new_defaults());
        }
        let raw = fs::read(&path)?;
        let mut progress: GlobalProgress = serde_json::from_slice(&raw)?;
        progress.normalize(COMMON_INT_COUNT, COMMON_BOOL_COUNT);
        Ok(progress)
    }

    /// 原子保存全局进度
    pub fn save_global(&self, progress: &GlobalProgress) -> Result<()> {
        atomic_write_json(&self.global_path(), progress)
    }

    /// 原子保存指定槽位快照
    pub fn save_slot<S: Serialize>(
        &self,
        kind: SaveSlotKind,
        script_name: String,
        summary_text: String,
        thumbnail_png_bytes: Option<Vec<u8>>,
        snapshot: S,
    ) -> Result<SaveSlotSummary> {
        let timestamp_unix = now_unix_secs();
        let file = SaveSlotFile {
            version: SAVE_FORMAT_VERSION,
            kind,
            timestamp_unix,
            script_name: script_name.clone(),
            summary_text: summary_text.clone(),
            thumbnail_png_bytes: thumbnail_png_bytes.clone(),
            snapshot,
        };
        let path = self.slot_path(kind)?;
        atomic_write_json(&path, &file)?;
        Ok(SaveSlotSummary {
            kind,
            exists: true,
            timestamp_unix,
            script_name,
            summary_text,
            thumbnail_png_bytes,
        })
    }

    /// 读取指定槽位快照
    pub fn load_slot<S: for<'de> Deserialize<'de>>(
        &self,
        kind: SaveSlotKind,
    ) -> Result<SaveSlotFile<S>> {
        let path = self.slot_path(kind)?;
        if !path.exists() {
            return Err(LcseError::SaveError(format!("存档槽 {:?} 为空", kind)));
        }
        let raw = fs::read(&path)?;
        let data: SaveSlotFile<S> = serde_json::from_slice(&raw)?;
        Ok(data)
    }

    /// 判断指定槽位是否存在有效存档
    pub fn slot_exists(&self, kind: SaveSlotKind) -> bool {
        self.slot_path(kind).map(|p| p.exists()).unwrap_or(false)
    }

    /// 删除指定槽位存档
    pub fn delete_slot(&self, kind: SaveSlotKind) -> Result<()> {
        let path = self.slot_path(kind)?;
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// 读取指定槽位摘要（仅提取展示卡片信息）
    pub fn read_slot_summary(&self, kind: SaveSlotKind) -> SaveSlotSummary {
        let Ok(path) = self.slot_path(kind) else {
            return empty_summary(kind);
        };
        let Ok(raw) = fs::read(&path) else {
            return empty_summary(kind);
        };
        #[derive(Deserialize)]
        struct HeaderOnly {
            timestamp_unix: u64,
            script_name: String,
            summary_text: String,
            thumbnail_png_bytes: Option<Vec<u8>>,
        }
        match serde_json::from_slice::<HeaderOnly>(&raw) {
            Ok(h) => SaveSlotSummary {
                kind,
                exists: true,
                timestamp_unix: h.timestamp_unix,
                script_name: h.script_name,
                summary_text: h.summary_text,
                thumbnail_png_bytes: h.thumbnail_png_bytes,
            },
            Err(_) => empty_summary(kind),
        }
    }

    /// 列出全部 100 个常规槽位摘要（供表现层分页渲染大卡片）
    pub fn list_normal_summaries(&self) -> Vec<SaveSlotSummary> {
        (0..NORMAL_SAVE_SLOT_COUNT)
            .map(|i| self.read_slot_summary(SaveSlotKind::Normal(i)))
            .collect()
    }

    /// 列出指定页（`page = 0..5`，每页 20 格）的常规槽位摘要
    pub fn list_page_summaries(&self, page: usize) -> Vec<SaveSlotSummary> {
        let start = page.min(4) * 20;
        (start..(start + 20).min(NORMAL_SAVE_SLOT_COUNT))
            .map(|i| self.read_slot_summary(SaveSlotKind::Normal(i)))
            .collect()
    }
}

fn empty_summary(kind: SaveSlotKind) -> SaveSlotSummary {
    SaveSlotSummary {
        kind,
        exists: false,
        timestamp_unix: 0,
        script_name: String::new(),
        summary_text: String::new(),
        thumbnail_png_bytes: None,
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 严格原子写盘：**写 `.tmp` → `flush` + `sync_all` (`fsync`) → 原子 `rename`**
pub fn atomic_write_json<T: Serialize>(target: &Path, value: &T) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        "{}.tmp",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("save")
    );
    let tmp_path = target.with_file_name(tmp_name);

    let payload = serde_json::to_vec_pretty(value)?;
    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(&payload)?;
        file.flush()?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, target)?;
    Ok(())
}

/// 紧凑十六进制位图序列化器：将 30,598 个 `bool` 压缩为 ~7.6 KB 字符串，避免 JSON 膨胀
mod bool_bitset_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bools: &[bool], serializer: S) -> Result<S::Ok, S::Error> {
        let byte_len = bools.len().div_ceil(8);
        let mut bytes = vec![0u8; byte_len];
        for (i, &b) in bools.iter().enumerate() {
            if b {
                bytes[i / 8] |= 1u8 << (i % 8);
            }
        }
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(12 + byte_len * 2);
        out.push_str(&bools.len().to_string());
        out.push(':');
        for b in bytes {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
        serializer.serialize_str(&out)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<bool>, D::Error> {
        let s = String::deserialize(deserializer)?;
        let Some((len_str, hex_str)) = s.split_once(':') else {
            return Err(serde::de::Error::custom("无效位图格式"));
        };
        let total_bits: usize = len_str
            .parse()
            .map_err(|_| serde::de::Error::custom("无效位图长度"))?;
        let hex_bytes = hex_str.as_bytes();
        let mut raw = Vec::with_capacity(hex_bytes.len() / 2);
        for &[hi_b, lo_b] in hex_bytes.as_chunks::<2>().0 {
            let hi = from_hex(hi_b).ok_or_else(|| serde::de::Error::custom("非法 hex"))?;
            let lo = from_hex(lo_b).ok_or_else(|| serde::de::Error::custom("非法 hex"))?;
            raw.push((hi << 4) | lo);
        }
        let mut out = vec![false; total_bits];
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(&byte) = raw.get(i / 8) {
                *slot = (byte & (1u8 << (i % 8))) != 0;
            }
        }
        Ok(out)
    }

    fn from_hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_progress_unlock_reset_and_atomic_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "lcse10_save_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mgr = SaveManager::new(&dir).unwrap();

        let mut gp = GlobalProgress::new_defaults();
        gp.common_ints[5] = 30; // 玩家自定义 BGM 音量
        gp.common_bools[100] = true;
        gp.unlock_all_gallery();
        let st = gp.stats();
        assert!(st.cleared);
        assert_eq!(st.cg_flags_unlocked, 792);
        assert_eq!(st.scenes_unlocked, 63);

        mgr.save_global(&gp).unwrap();
        // 再次原子覆盖写，验证 Windows 上 rename 覆盖正常且不残留 .tmp
        mgr.save_global(&gp).unwrap();
        assert!(!dir.join("global.json.tmp").exists());

        let loaded = mgr.load_global().unwrap();
        assert_eq!(loaded, gp);
        assert!(loaded.common_bools[100]);

        // 一键重置应清空鉴赏与已读，但保留玩家音量设置
        let mut reset_gp = loaded;
        reset_gp.reset_gallery_and_read();
        assert_eq!(reset_gp.common_ints[5], 30);
        assert_eq!(reset_gp.stats().cg_flags_unlocked, 0);
        assert_eq!(reset_gp.stats().scenes_unlocked, 0);
        assert_eq!(reset_gp.stats().read_messages, 0);
        assert!(!reset_gp.stats().cleared);

        // 验证常规槽、QSave、AutoSave 物理隔离
        mgr.save_slot(SaveSlotKind::Normal(0), "00".into(), "序章".into(), None, 111u32)
            .unwrap();
        mgr.save_slot(SaveSlotKind::Quick, "A11".into(), "快存".into(), None, 222u32)
            .unwrap();
        mgr.save_slot(SaveSlotKind::Auto, "B22".into(), "自动".into(), None, 333u32)
            .unwrap();

        assert_eq!(mgr.load_slot::<u32>(SaveSlotKind::Normal(0)).unwrap().snapshot, 111);
        assert_eq!(mgr.load_slot::<u32>(SaveSlotKind::Quick).unwrap().snapshot, 222);
        assert_eq!(mgr.load_slot::<u32>(SaveSlotKind::Auto).unwrap().snapshot, 333);

        let _ = fs::remove_dir_all(&dir);
    }
}
