//! 双归档定位读虚拟文件系统（VFS）
//!
//! 严格遵守架构红线：
//! - 绝对禁止 `memmap2`，彻底规避 iOS 3GB RAM 页缓存膨胀与后台 `SIGBUS`；
//! - Windows 使用 `std::os::windows::fs::FileExt::seek_read`，Unix/iOS 使用 `std::os::unix::fs::FileExt::read_at`；
//! - `.lst` 采用 `(EntryType, lowercase_name)` 双键索引，彻底解决 `CHUI` 同时存在 `type=1`（SNX）与 `type=3`（PNG）的碰撞；
//! - 根目录外置资产（`bgm01..11.ogg`、`WenQuanYi_CNJP.ttf` 等）支持 APFS 大小写无关匹配。

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use encoding_rs::SHIFT_JIS;

use crate::{LcseError, Result};

/// `.lst` 索引记录定长字节数（offset 4B + length 4B + name 64B + type 4B）
const LST_RECORD_SIZE: usize = 76;
/// LCSE ver1.0 `.lst` 单字节 XOR 密钥（注意：ver1.661 为 0x02，本引擎实证为 0x01）
const LST_XOR_KEY: u8 = 0x01;
const LST_XOR_KEY32: u32 = 0x0101_0101;

/// 封包内条目类型（对应 `.lst` 明文 `type` 字段）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryType {
    /// `type = 1`：SNX 脚本与 `NECEMEM`
    Script = 1,
    /// `type = 3`：PNG 图像与灰度 Mask
    Image = 3,
    /// `type = 5`：OGG Vorbis 音效与语音
    Sound = 5,
}

impl EntryType {
    /// 从 `.lst` 原始 `u32` 转换为 `EntryType`
    pub fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::Script),
            3 => Some(Self::Image),
            5 => Some(Self::Sound),
            _ => None,
        }
    }
}

/// 单个封包索引项
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    /// 原始大小写名称（CP932 解码）
    pub original_name: String,
    /// 归一化小写名称
    pub lower_name: String,
    /// 在数据文件中的字节偏移
    pub offset: u64,
    /// 字节长度
    pub length: usize,
    /// 条目类型
    pub entry_type: EntryType,
}

/// 基于定位读（`pread`/`seek_read`）的单归档读取器，零 `mmap`
pub struct PositionedArchive {
    data_file: File,
    data_len: u64,
    /// 双键索引 `(entry_type, lowercase_name)`
    entries: HashMap<(EntryType, String), ArchiveEntry>,
}

impl PositionedArchive {
    /// 从 `.lst` 索引文件与数据本体文件打开归档（仅在内存常驻紧凑索引表）
    pub fn open(lst_path: &Path, data_path: &Path) -> Result<Self> {
        let lst_bytes = fs::read(lst_path)?;
        let data_file = File::open(data_path)?;
        let data_len = data_file.metadata()?.len();

        let entries = parse_lst_bytes(&lst_bytes, data_len)?;
        Ok(Self {
            data_file,
            data_len,
            entries,
        })
    }

    /// 按 `(entry_type, name)` 双键查询（大小写无关）
    pub fn get(&self, entry_type: EntryType, name: &str) -> Option<&ArchiveEntry> {
        self.entries.get(&(entry_type, name.to_ascii_lowercase()))
    }

    /// 定位读取指定条目原始字节（无锁并发安全，不改变文件游标）
    pub fn read_entry(&self, entry_type: EntryType, name: &str) -> Result<Vec<u8>> {
        let entry = self
            .get(entry_type, name)
            .ok_or_else(|| LcseError::AssetNotFound {
                kind: match entry_type {
                    EntryType::Script => "script",
                    EntryType::Image => "image",
                    EntryType::Sound => "sound",
                },
                name: name.to_string(),
            })?;
        self.read_slice(entry.offset, entry.length)
    }

    /// 直接按偏移和长度定位读满
    pub fn read_slice(&self, offset: u64, length: usize) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(length as u64)
            .ok_or_else(|| LcseError::ArchiveFormat("归档偏移溢出".into()))?;
        if end > self.data_len {
            return Err(LcseError::ArchiveFormat(format!(
                "归档读取越界: offset={offset}, len={length}, file_len={}",
                self.data_len
            )));
        }
        let mut buf = vec![0u8; length];
        read_exact_at(&self.data_file, offset, &mut buf)?;
        Ok(buf)
    }

    /// 返回全部索引条目迭代
    pub fn iter_entries(&self) -> impl Iterator<Item = &ArchiveEntry> {
        self.entries.values()
    }

    /// 条目总数
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// 解析 `.lst` 字节流为 `(EntryType, lowercase_name)` 双键索引表
pub fn parse_lst_bytes(
    data: &[u8],
    data_file_len: u64,
) -> Result<HashMap<(EntryType, String), ArchiveEntry>> {
    if data.len() < 4 {
        return Err(LcseError::ArchiveFormat("LST 文件不足 4 字节".into()));
    }
    let raw_count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) ^ LST_XOR_KEY32;
    let max_records = (data.len() - 4) / LST_RECORD_SIZE;
    let count = (raw_count as usize).min(max_records);

    let mut map = HashMap::with_capacity(count);
    for i in 0..count {
        let base = 4 + i * LST_RECORD_SIZE;
        let rec = &data[base..base + LST_RECORD_SIZE];

        let offset = (u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]) ^ LST_XOR_KEY32) as u64;
        let length =
            (u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]) ^ LST_XOR_KEY32) as usize;
        let raw_type = u32::from_le_bytes([rec[72], rec[73], rec[74], rec[75]]);

        let Some(entry_type) = EntryType::from_raw(raw_type) else {
            return Err(LcseError::ArchiveFormat(format!(
                "未知 LST 条目类型: {raw_type} (index={i})"
            )));
        };

        // 仅对非零字节执行 XOR 0x01，截断到首个 NUL 字节
        let mut name_buf = [0u8; 64];
        let mut name_len = 0usize;
        for (dst, &src) in name_buf.iter_mut().zip(&rec[8..72]) {
            if src == 0 {
                break;
            }
            *dst = src ^ LST_XOR_KEY;
            name_len += 1;
        }
        let (decoded, _, _) = SHIFT_JIS.decode(&name_buf[..name_len]);
        let original_name = decoded.into_owned();
        let lower_name = original_name.to_ascii_lowercase();

        if offset.saturating_add(length as u64) > data_file_len {
            return Err(LcseError::ArchiveFormat(format!(
                "条目 `{original_name}` (type={raw_type}) 超出数据文件边界: offset={offset}, len={length}, file_len={data_file_len}"
            )));
        }

        let entry = ArchiveEntry {
            original_name,
            lower_name: lower_name.clone(),
            offset,
            length,
            entry_type,
        };
        map.insert((entry_type, lower_name), entry);
    }

    Ok(map)
}

/// 跨平台无锁定位读满实现（Windows: `seek_read`, Unix/iOS: `read_at`）
fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<()> {
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;

    while !buf.is_empty() {
        #[cfg(windows)]
        let n = file.seek_read(buf, offset)?;
        #[cfg(unix)]
        let n = file.read_at(buf, offset)?;

        if n == 0 {
            return Err(LcseError::ArchiveFormat(format!(
                "定位读意外到达 EOF (offset={offset}, remaining={})",
                buf.len()
            )));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// BYOA 必需资产校验报告（供 iOS 缺包指引页消费）
#[derive(Debug, Clone, Default)]
pub struct AssetMountReport {
    pub missing_files: Vec<String>,
    pub script_count: usize,
    pub image_count: usize,
    pub sound_count: usize,
    pub bgm_count: usize,
    pub font_path: Option<PathBuf>,
}

impl AssetMountReport {
    /// 核心必需文件是否全部就绪
    pub fn is_complete(&self) -> bool {
        self.missing_files.is_empty()
    }
}

/// 《機動娼艦ヴィクトワール》虚拟文件系统
///
/// 统一托管：
/// - `lcsebody1`（脚本 + PNG 图像双键索引）
/// - `SoundPackSEVo`（8,874 条 OGG 音效/语音）
/// - 根目录外置资产（`bgm01..11.ogg`、`WenQuanYi_CNJP.ttf`，APFS 大小写无关）
pub struct Vfs {
    root_dir: PathBuf,
    main_pack: PositionedArchive,
    sound_pack: PositionedArchive,
    /// 根目录文件大小写无关映射：`lowercase_filename -> 实际路径`
    external_files: HashMap<String, PathBuf>,
}

impl Vfs {
    /// 预扫描目录（不打开大归档），快速检查 BYOA 必需文件是否齐全
    pub fn probe_required_assets(root_dir: &Path) -> AssetMountReport {
        let files = scan_root_case_insensitive(root_dir);
        let mut required = vec![
            "lcsebody1".to_string(),
            "lcsebody1.lst".to_string(),
            "soundpacksevo".to_string(),
            "soundpacksevo.lst".to_string(),
            "wenquanyi_cnjp.ttf".to_string(),
        ];
        for i in 1..=11 {
            required.push(format!("bgm{i:02}.ogg"));
        }

        let mut report = AssetMountReport {
            font_path: files.get("wenquanyi_cnjp.ttf").cloned(),
            ..Default::default()
        };
        for req in required {
            if !files.contains_key(&req) {
                report.missing_files.push(req);
            }
        }
        report.bgm_count = (1..=11)
            .filter(|i| files.contains_key(&format!("bgm{i:02}.ogg")))
            .count();
        report
    }

    /// 从游戏资产目录挂载完整 VFS（只读，零修改原盘）
    pub fn open(root_dir: impl AsRef<Path>) -> Result<Self> {
        let root_dir = root_dir.as_ref().to_path_buf();
        let external_files = scan_root_case_insensitive(&root_dir);

        let resolve = |lower_name: &str| -> Result<PathBuf> {
            external_files
                .get(lower_name)
                .cloned()
                .ok_or_else(|| LcseError::AssetNotFound {
                    kind: "root_file",
                    name: lower_name.to_string(),
                })
        };

        let main_lst = resolve("lcsebody1.lst")?;
        let main_dat = resolve("lcsebody1")?;
        let snd_lst = resolve("soundpacksevo.lst")?;
        let snd_dat = resolve("soundpacksevo")?;

        let main_pack = PositionedArchive::open(&main_lst, &main_dat)?;
        let sound_pack = PositionedArchive::open(&snd_lst, &snd_dat)?;

        Ok(Self {
            root_dir,
            main_pack,
            sound_pack,
            external_files,
        })
    }

    /// 游戏资产根目录
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// 主封包引用（脚本与图像）
    pub fn main_pack(&self) -> &PositionedArchive {
        &self.main_pack
    }

    /// 音频封包引用（SE 与语音）
    pub fn sound_pack(&self) -> &PositionedArchive {
        &self.sound_pack
    }

    /// 读取脚本或 `NECEMEM` 原始加密字节（`type=1`）
    pub fn read_script_raw(&self, name: &str) -> Result<Vec<u8>> {
        self.main_pack.read_entry(EntryType::Script, name)
    }

    /// 读取 PNG 图像或灰度 Mask 原始字节（`type=3`）
    pub fn read_image_raw(&self, name: &str) -> Result<Vec<u8>> {
        self.main_pack.read_entry(EntryType::Image, name)
    }

    /// 读取 `SoundPackSEVo` 中的 OGG 音效/语音字节（`type=5`）
    pub fn read_sound_raw(&self, name: &str) -> Result<Vec<u8>> {
        self.sound_pack.read_entry(EntryType::Sound, name)
    }

    /// 解析根目录外置 BGM 路径（支持传 `bgm01`、`BGM01` 或 `bgm01.ogg`）
    pub fn resolve_bgm_path(&self, name: &str) -> Option<&PathBuf> {
        let lower = name.to_ascii_lowercase();
        let key = if lower.ends_with(".ogg") {
            lower
        } else {
            format!("{lower}.ogg")
        };
        self.external_files.get(&key)
    }

    /// 读取根目录外置 BGM 原始字节
    pub fn read_bgm_raw(&self, name: &str) -> Result<Vec<u8>> {
        let path = self
            .resolve_bgm_path(name)
            .ok_or_else(|| LcseError::AssetNotFound {
                kind: "bgm",
                name: name.to_string(),
            })?;
        Ok(fs::read(path)?)
    }

    /// 获取外置字体 `WenQuanYi_CNJP.ttf` 路径
    pub fn font_path(&self) -> Option<&PathBuf> {
        self.external_files.get("wenquanyi_cnjp.ttf")
    }

    /// 判断脚本是否存在（`type=1`）
    pub fn has_script(&self, name: &str) -> bool {
        self.main_pack.get(EntryType::Script, name).is_some()
    }

    /// 判断图像是否存在（`type=3`）
    pub fn has_image(&self, name: &str) -> bool {
        self.main_pack.get(EntryType::Image, name).is_some()
    }

    /// 判断音效/语音是否存在（`type=5`）
    pub fn has_sound(&self, name: &str) -> bool {
        self.sound_pack.get(EntryType::Sound, name).is_some()
    }

    /// 判断外置 BGM 是否存在
    pub fn has_bgm(&self, name: &str) -> bool {
        self.resolve_bgm_path(name).is_some()
    }

    /// 列出全部脚本条目（不含 `NECEMEM`）
    pub fn list_snx_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .main_pack
            .iter_entries()
            .filter(|e| e.entry_type == EntryType::Script && e.lower_name != "necemem")
            .map(|e| e.original_name.clone())
            .collect();
        names.sort();
        names
    }

    /// 列出全部图像条目名称
    pub fn list_image_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .main_pack
            .iter_entries()
            .filter(|e| e.entry_type == EntryType::Image)
            .map(|e| e.original_name.clone())
            .collect();
        names.sort();
        names
    }

    /// 列出全部音频条目名称
    pub fn list_sound_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .sound_pack
            .iter_entries()
            .filter(|e| e.entry_type == EntryType::Sound)
            .map(|e| e.original_name.clone())
            .collect();
        names.sort();
        names
    }

    /// 产出当前已挂载资产统计报告
    pub fn mount_report(&self) -> AssetMountReport {
        let mut report = Self::probe_required_assets(&self.root_dir);
        report.script_count = self
            .main_pack
            .iter_entries()
            .filter(|e| e.entry_type == EntryType::Script)
            .count();
        report.image_count = self
            .main_pack
            .iter_entries()
            .filter(|e| e.entry_type == EntryType::Image)
            .count();
        report.sound_count = self.sound_pack.len();
        report
    }
}

/// 扫描根目录一级文件，构建大小写无关映射（兼容 iOS APFS 大小写敏感分区）
fn scan_root_case_insensitive(root_dir: &Path) -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    let Ok(rd) = fs::read_dir(root_dir) else {
        return map;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                map.insert(fname.to_ascii_lowercase(), path);
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lst_dual_key_handles_same_name_collision() {
        // 构造两条同名 "CHUI" 但 type 分别为 1 (Script) 和 3 (Image) 的虚拟 LST
        let mut raw = Vec::new();
        raw.extend_from_slice(&(2u32 ^ LST_XOR_KEY32).to_le_bytes());

        for &(off, len, ft) in &[(0u32, 16u32, 1u32), (16u32, 32u32, 3u32)] {
            raw.extend_from_slice(&(off ^ LST_XOR_KEY32).to_le_bytes());
            raw.extend_from_slice(&(len ^ LST_XOR_KEY32).to_le_bytes());
            let mut name_field = [0u8; 64];
            for (i, &b) in b"CHUI".iter().enumerate() {
                name_field[i] = b ^ LST_XOR_KEY;
            }
            raw.extend_from_slice(&name_field);
            raw.extend_from_slice(&ft.to_le_bytes());
        }

        let map = parse_lst_bytes(&raw, 64).expect("解析合成 LST 应成功");
        assert_eq!(map.len(), 2);
        let snx = map.get(&(EntryType::Script, "chui".into())).unwrap();
        let img = map.get(&(EntryType::Image, "chui".into())).unwrap();
        assert_eq!((snx.offset, snx.length), (0, 16));
        assert_eq!((img.offset, img.length), (16, 32));
    }
}
