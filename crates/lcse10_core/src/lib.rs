//! `lcse10_core` — LC-ScriptEngine ver1.0 纯 Rust 确定性核心引擎
//!
//! 专为《機動娼艦ヴィクトワール》iOS/PC 1:1 原生移植打造，与 LCSE ver1.661 完全物理隔离：
//! - `vfs`：无 `memmap2`，全程 `pread`/`seek_read` 定位读 + `(file_type, lowercase_name)` 双键索引；
//! - `text`：CP932 解码 + 完整 1,023 对 UIF 字符置换 + 控制码与整数插值解析 + 双语路由位；
//! - `snx`：`NECEMEM` 与 XOR `0x02` SNX 字节码静态解析与全量审计；
//! - `compositing`：PNG 解码 + 反相灰度 Mask 合成（含异尺越界保护）+ 精准 RGBA 字节计账 LRU；
//! - `save`：100 格常规槽 + 独立 QSave/AutoSave + 全局进度与全解锁/重置 + `.tmp`+`fsync`+原子 `rename`；
//! - `vm`：19 Opcode + 95 Syscall 确定性协程状态机（`SC 26/44/79/85/97/99/106/131/132/135` 真实语义）。

pub mod compositing;
pub mod save;
pub mod snx;
pub mod text;
pub mod vfs;
pub mod vm;

use thiserror::Error;

/// `lcse10_core` 统一错误类型
#[derive(Debug, Error)]
pub enum LcseError {
    /// I/O 错误
    #[error("I/O 错误: {0}")]
    Io(#[from] std::io::Error),

    /// JSON 序列化/反序列化错误
    #[error("JSON 解析错误: {0}")]
    Json(#[from] serde_json::Error),

    /// 封包或索引格式非法
    #[error("封包格式错误: {0}")]
    ArchiveFormat(String),

    /// 资产缺失
    #[error("资产缺失 ({kind}): {name}")]
    AssetNotFound { kind: &'static str, name: String },

    /// SNX 或 NECEMEM 解析错误
    #[error("脚本解析错误 ({script}): {reason}")]
    ScriptFormat { script: String, reason: String },

    /// 发现未知字节码 Opcode
    #[error("未知字节码 Opcode: 0x{opcode:02X} (脚本={script}, pc={pc})")]
    UnknownOpcode {
        script: String,
        pc: usize,
        opcode: u32,
    },

    /// 发现未知 Syscall 编号
    #[error("未知 Syscall: SC_{syscall_id} (脚本={script}, pc={pc})")]
    UnknownSyscall {
        script: String,
        pc: usize,
        syscall_id: u32,
    },

    /// VM 运行时错误
    #[error("虚拟机运行时错误: {0}")]
    VmRuntime(String),

    /// PNG 图像解码或合成错误
    #[error("图像解码错误 ({name}): {reason}")]
    ImageDecode { name: String, reason: String },

    /// 存档读写错误
    #[error("存档错误: {0}")]
    SaveError(String),
}

pub type Result<T> = std::result::Result<T, LcseError>;
