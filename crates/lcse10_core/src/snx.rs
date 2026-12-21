//! `NECEMEM` 与 SNX 字节码静态解析模块（LC-ScriptEngine ver1.0）
//!
//! 实证规范：
//! - 全部 115 条 `type=1`（1 条 `NECEMEM` + 114 条 SNX）统一使用 XOR `0x02` 解密；
//! - `NECEMEM`（512 B）：8 × `u32` 池尺寸 + 120 × `i32` 常量整数；
//! - SNX：8 B 头（`n_inst: u32`, `str_pool_size: u32`）+ `n_inst × 12 B` 定长指令 + 长度前缀字符串池；
//! - 全量 114 个 SNX 仅使用 19 个栈式 Opcode 与 95 个 Syscall。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::text::{decode_cp932_plain, LanguageMode};
use crate::vfs::Vfs;
use crate::{LcseError, Result};

/// LCSE ver1.0 SNX/NECEMEM 单字节 XOR 密钥
pub const SNX_XOR_KEY: u8 = 0x02;

/// `NECEMEM` 内存池配置与常量表
#[derive(Debug, Clone)]
pub struct Necemem {
    pub n_int: usize,
    pub n_bool: usize,
    pub n_str: usize,
    pub n_const_int: usize,
    pub n_const_bool: usize,
    pub n_const_str: usize,
    pub n_common_int: usize,
    pub n_common_bool: usize,
    pub const_ints: Vec<i32>,
}

impl Necemem {
    /// 从原始（XOR `0x02` 加密的）`NECEMEM` 字节解析
    pub fn parse_encrypted(raw: &[u8]) -> Result<Self> {
        let dec: Vec<u8> = raw.iter().map(|&b| b ^ SNX_XOR_KEY).collect();
        if dec.len() < 32 {
            return Err(LcseError::ScriptFormat {
                script: "NECEMEM".into(),
                reason: format!("长度不足 32 字节: {}", dec.len()),
            });
        }
        let rd_u32 = |off: usize| -> u32 {
            u32::from_le_bytes([dec[off], dec[off + 1], dec[off + 2], dec[off + 3]])
        };
        let n_int = rd_u32(0) as usize;
        let n_bool = rd_u32(4) as usize;
        let n_str = rd_u32(8) as usize;
        let n_const_int = rd_u32(12) as usize;
        let n_const_bool = rd_u32(16) as usize;
        let n_const_str = rd_u32(20) as usize;
        let n_common_int = rd_u32(24) as usize;
        let n_common_bool = rd_u32(28) as usize;

        let const_end = 32 + n_const_int * 4;
        if dec.len() < const_end {
            return Err(LcseError::ScriptFormat {
                script: "NECEMEM".into(),
                reason: format!("常量表越界: need={const_end}, actual={}", dec.len()),
            });
        }
        let mut const_ints = Vec::with_capacity(n_const_int);
        for i in 0..n_const_int {
            let off = 32 + i * 4;
            const_ints.push(i32::from_le_bytes([
                dec[off],
                dec[off + 1],
                dec[off + 2],
                dec[off + 3],
            ]));
        }

        Ok(Self {
            n_int,
            n_bool,
            n_str,
            n_const_int,
            n_const_bool,
            n_const_str,
            n_common_int,
            n_common_bool,
            const_ints,
        })
    }
}

/// 强类型 SNX 字节码指令枚举（涵盖全盘 19 个实证 Opcode + 算术预留）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpCode {
    /// `0x00`：停机/脚本结束
    Halt,
    /// `0x01`：整数加
    Add,
    /// `0x02`：整数减
    Sub,
    /// `0x03`：整数乘
    Mul,
    /// `0x04`：整数除（预留）
    Div,
    /// `0x05`：整数取模（预留）
    Mod,
    /// `0x06`：一元取负
    Neg,
    /// `0x07`：比较（`a1`: 0==, 1!=, 2<, 3<=, 4>, 5>=）
    Cmp,
    /// `0x08`：无条件跳转 (`pc = a2`)
    Jmp,
    /// `0x09`：非零跳转（若 `a1 != 0` 则是短路 `||`：跳转时压回 `true`）
    Jnz,
    /// `0x0A`：为零跳转（若 `a1 != 0` 则是短路 `&&`：跳转时压回 `false`）
    Jz,
    /// `0x0B`：赋值（`*ref = val`，并压入赋值结果）
    Assign,
    /// `0x0C`：弹栈丢弃
    Pop,
    /// `0x0D`：系统调用 `SC_{a1}`
    Syscall,
    /// `0x0E`：子脚本返回
    Return,
    /// `0x0F`：压入变量值 (`a1 = base_idx`, `a2 = scope`)
    PushVar,
    /// `0x10`：压入变量引用 (`a1 = base_idx`, `a2 = scope`)
    PushRef,
    /// `0x11`：压入立即数 (`a1`: 0=Int, 1=Bool, 2=StrOffset, `a2 = payload`)
    PushImm,
    /// `0x12`：前缀自增 `++(*ref)`
    Inc,
    /// `0x13`：前缀自减 `--(*ref)`
    Dec,
    /// `0x15`：源码行号标记（调试用空操作）
    Line,
}

impl OpCode {
    /// 从原始 `u32` 解析，遇到未知 Opcode 返回 `None`
    pub fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0x00 => Some(Self::Halt),
            0x01 => Some(Self::Add),
            0x02 => Some(Self::Sub),
            0x03 => Some(Self::Mul),
            0x04 => Some(Self::Div),
            0x05 => Some(Self::Mod),
            0x06 => Some(Self::Neg),
            0x07 => Some(Self::Cmp),
            0x08 => Some(Self::Jmp),
            0x09 => Some(Self::Jnz),
            0x0A => Some(Self::Jz),
            0x0B => Some(Self::Assign),
            0x0C => Some(Self::Pop),
            0x0D => Some(Self::Syscall),
            0x0E => Some(Self::Return),
            0x0F => Some(Self::PushVar),
            0x10 => Some(Self::PushRef),
            0x11 => Some(Self::PushImm),
            0x12 => Some(Self::Inc),
            0x13 => Some(Self::Dec),
            0x15 => Some(Self::Line),
            _ => None,
        }
    }

    /// 还原为原始数字编码
    pub fn as_raw(self) -> u32 {
        match self {
            Self::Halt => 0x00,
            Self::Add => 0x01,
            Self::Sub => 0x02,
            Self::Mul => 0x03,
            Self::Div => 0x04,
            Self::Mod => 0x05,
            Self::Neg => 0x06,
            Self::Cmp => 0x07,
            Self::Jmp => 0x08,
            Self::Jnz => 0x09,
            Self::Jz => 0x0A,
            Self::Assign => 0x0B,
            Self::Pop => 0x0C,
            Self::Syscall => 0x0D,
            Self::Return => 0x0E,
            Self::PushVar => 0x0F,
            Self::PushRef => 0x10,
            Self::PushImm => 0x11,
            Self::Inc => 0x12,
            Self::Dec => 0x13,
            Self::Line => 0x15,
        }
    }
}

/// 实证合法的全部 95 个 Syscall 白名单
pub const KNOWN_SYSCALLS: &[u32] = &[
    10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 26, 27, 29, 30, 31, 32, 33, 34, 35, 36,
    37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 54, 55, 56, 57, 58, 59, 60, 61,
    62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 73, 74, 75, 76, 77, 79, 80, 81, 82, 83, 84, 85, 86, 87,
    88, 89, 91, 92, 94, 95, 96, 97, 98, 99, 100, 106, 112, 114, 119, 121, 125, 126, 128, 129, 131,
    132, 135,
];

/// 判断 Syscall 编号是否属于实证的 95 个已知调用
pub fn is_known_syscall(id: u32) -> bool {
    KNOWN_SYSCALLS.binary_search(&id).is_ok()
}

/// 单条解码后的 SNX 指令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instruction {
    pub op: OpCode,
    pub a1: u32,
    pub a2: u32,
}

/// 已静态解析的单个 SNX 脚本
#[derive(Debug, Clone)]
pub struct SnxScript {
    pub name: String,
    pub instructions: Vec<Instruction>,
    pub string_pool: Vec<u8>,
}

impl SnxScript {
    /// 从原始 XOR `0x02` 加密字节解析 SNX（严格验证全部 Opcode 与字符串池边界）
    pub fn parse_encrypted(name: impl Into<String>, raw: &[u8]) -> Result<Self> {
        let name = name.into();
        if raw.len() < 8 {
            return Err(LcseError::ScriptFormat {
                script: name,
                reason: format!("SNX 长度不足 8 字节: {}", raw.len()),
            });
        }
        let dec: Vec<u8> = raw.iter().map(|&b| b ^ SNX_XOR_KEY).collect();
        let n_inst = u32::from_le_bytes([dec[0], dec[1], dec[2], dec[3]]) as usize;
        let str_pool_size = u32::from_le_bytes([dec[4], dec[5], dec[6], dec[7]]) as usize;

        let code_end = 8usize
            .checked_add(
                n_inst
                    .checked_mul(12)
                    .ok_or_else(|| LcseError::ScriptFormat {
                        script: name.clone(),
                        reason: "指令数乘法溢出".into(),
                    })?,
            )
            .ok_or_else(|| LcseError::ScriptFormat {
                script: name.clone(),
                reason: "代码段偏移溢出".into(),
            })?;

        let expected_total = code_end
            .checked_add(str_pool_size)
            .ok_or_else(|| LcseError::ScriptFormat {
                script: name.clone(),
                reason: "字符串池大小溢出".into(),
            })?;

        if dec.len() != expected_total {
            return Err(LcseError::ScriptFormat {
                script: name,
                reason: format!(
                    "字节长度不匹配: expected={expected_total} (n_inst={n_inst}, str_pool={str_pool_size}), actual={}",
                    dec.len()
                ),
            });
        }

        let string_pool = dec[code_end..].to_vec();
        let mut instructions = Vec::with_capacity(n_inst);

        for pc in 0..n_inst {
            let base = 8 + pc * 12;
            let raw_op =
                u32::from_le_bytes([dec[base], dec[base + 1], dec[base + 2], dec[base + 3]]);
            let a1 =
                u32::from_le_bytes([dec[base + 4], dec[base + 5], dec[base + 6], dec[base + 7]]);
            let a2 =
                u32::from_le_bytes([dec[base + 8], dec[base + 9], dec[base + 10], dec[base + 11]]);

            let op = OpCode::from_raw(raw_op).ok_or_else(|| LcseError::UnknownOpcode {
                script: name.clone(),
                pc,
                opcode: raw_op,
            })?;

            // 验证字符串立即数偏移合法性
            if op == OpCode::PushImm && a1 == 2 {
                let off = a2 as usize;
                if off + 4 > string_pool.len() {
                    return Err(LcseError::ScriptFormat {
                        script: name,
                        reason: format!("字符串池偏移越界: pc={pc}, off={off}"),
                    });
                }
                let slen = u32::from_le_bytes([
                    string_pool[off],
                    string_pool[off + 1],
                    string_pool[off + 2],
                    string_pool[off + 3],
                ]) as usize;
                if off + 4 + slen > string_pool.len() {
                    return Err(LcseError::ScriptFormat {
                        script: name,
                        reason: format!("字符串内容越界: pc={pc}, off={off}, len={slen}"),
                    });
                }
            }

            // 验证已知 Syscall
            if op == OpCode::Syscall && !is_known_syscall(a1) {
                return Err(LcseError::UnknownSyscall {
                    script: name,
                    pc,
                    syscall_id: a1,
                });
            }

            instructions.push(Instruction { op, a1, a2 });
        }

        Ok(Self {
            name,
            instructions,
            string_pool,
        })
    }

    /// 按偏移读取字符串池中的原始字节切片（不含前 4 字节长度头）
    pub fn get_raw_string(&self, offset: u32) -> Result<&[u8]> {
        let off = offset as usize;
        if off + 4 > self.string_pool.len() {
            return Err(LcseError::ScriptFormat {
                script: self.name.clone(),
                reason: format!("字符串偏移越界: {offset}"),
            });
        }
        let len = u32::from_le_bytes([
            self.string_pool[off],
            self.string_pool[off + 1],
            self.string_pool[off + 2],
            self.string_pool[off + 3],
        ]) as usize;
        let end = off + 4 + len;
        if end > self.string_pool.len() {
            return Err(LcseError::ScriptFormat {
                script: self.name.clone(),
                reason: format!("字符串切片越界: offset={offset}, len={len}"),
            });
        }
        Ok(&self.string_pool[off + 4..end])
    }
}

/// 静态资产引用缺失记录
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingAssetRef {
    pub script: String,
    pub pc: usize,
    pub syscall_id: u32,
    pub asset_kind: &'static str,
    pub asset_name: String,
    pub is_reachable_script: bool,
}

/// 全量 114 SNX 静态审计结果
#[derive(Debug, Clone)]
pub struct FullScriptAudit {
    pub total_scripts: usize,
    pub total_instructions: usize,
    pub unique_opcodes: BTreeSet<u32>,
    pub unique_syscalls: BTreeSet<u32>,
    pub opcode_counts: BTreeMap<u32, usize>,
    pub syscall_counts: BTreeMap<u32, usize>,
    /// 从 `INIT` 与 `RCLICK` 可达的脚本集合（小写）
    pub reachable_scripts: BTreeSet<String>,
    /// 未被任何可达脚本调用的原盘死脚本集合（小写）
    pub unreachable_scripts: BTreeSet<String>,
    /// 可达剧情脚本中缺失的资产引用（排除已知原盘 `_OCM` 3 个已删差分条目与 `'0'` 语音占位）
    pub reachable_missing_assets: Vec<MissingAssetRef>,
    /// 死脚本或原盘已知废弃条目中缺失的引用（如 `COCYT`、`_SB_MESSAGETOUKA1..5`、`_OCM` 3 个废弃差分）
    pub dead_or_legacy_missing_assets: Vec<MissingAssetRef>,
}

/// 原盘 `_OCM` 脚本中已实证缺失图像的 3 条废弃差分（正篇脚本已删图，VM 遇到时自动跳过）
const LEGACY_MISSING_OCM_IMAGES: &[&str] = &["e_a11_1_07", "e_f11_2_05", "e_h11_2_09"];

/// 使用多线程并行对 VFS 内全部 SNX 执行零遗漏静态字节码 + 资产引用审计
pub fn audit_all_scripts(vfs: &Vfs) -> Result<FullScriptAudit> {
    let snx_names = vfs.list_snx_names();
    let total_scripts = snx_names.len();

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(total_scripts.max(1));
    let chunk_size = total_scripts.div_ceil(threads);

    // 并行解析全部 SNX
    let parsed_chunks: Result<Vec<Vec<SnxScript>>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in snx_names.chunks(chunk_size) {
            handles.push(scope.spawn(move || -> Result<Vec<SnxScript>> {
                let mut out = Vec::with_capacity(chunk.len());
                for name in chunk {
                    let raw = vfs.read_script_raw(name)?;
                    out.push(SnxScript::parse_encrypted(name.clone(), &raw)?);
                }
                Ok(out)
            }));
        }
        let mut results = Vec::with_capacity(handles.len());
        for h in handles {
            let chunk_res = h
                .join()
                .map_err(|_| LcseError::VmRuntime("静态审计工作线程 panic".into()))??;
            results.push(chunk_res);
        }
        Ok(results)
    });

    let scripts: Vec<SnxScript> = parsed_chunks?.into_iter().flatten().collect();

    // 构建脚本调用图与资产引用表
    let mut call_graph: HashMap<String, Vec<String>> = HashMap::new();
    let mut all_refs: Vec<(String, usize, u32, &'static str, String)> = Vec::new();
    let mut total_instructions = 0usize;
    let mut unique_opcodes = BTreeSet::new();
    let mut unique_syscalls = BTreeSet::new();
    let mut opcode_counts = BTreeMap::new();
    let mut syscall_counts = BTreeMap::new();

    for script in &scripts {
        let sname_low = script.name.to_ascii_lowercase();
        total_instructions += script.instructions.len();
        let mut stack: Vec<Option<String>> = Vec::new();

        for (pc, inst) in script.instructions.iter().enumerate() {
            let raw_op = inst.op.as_raw();
            unique_opcodes.insert(raw_op);
            *opcode_counts.entry(raw_op).or_insert(0) += 1;

            match inst.op {
                OpCode::PushImm => {
                    if inst.a1 == 2 {
                        let raw_str = script.get_raw_string(inst.a2)?;
                        let s = decode_cp932_plain(raw_str, LanguageMode::Japanese);
                        stack.push(Some(s));
                    } else {
                        stack.push(None);
                    }
                }
                OpCode::PushVar | OpCode::PushRef => {
                    if inst.a2 % 2 == 1 {
                        stack.pop();
                    }
                    stack.push(None);
                }
                OpCode::Add
                | OpCode::Sub
                | OpCode::Mul
                | OpCode::Div
                | OpCode::Mod
                | OpCode::Cmp
                | OpCode::Assign => {
                    stack.pop();
                    stack.pop();
                    stack.push(None);
                }
                OpCode::Neg | OpCode::Inc | OpCode::Dec => {
                    stack.pop();
                    stack.push(None);
                }
                OpCode::Pop | OpCode::Jnz | OpCode::Jz => {
                    stack.pop();
                }
                OpCode::Halt | OpCode::Jmp | OpCode::Return => {
                    stack.clear();
                }
                OpCode::Line => {}
                OpCode::Syscall => {
                    unique_syscalls.insert(inst.a1);
                    *syscall_counts.entry(inst.a1).or_insert(0) += 1;

                    match inst.a1 {
                        10 | 11 => {
                            if let Some(Some(target)) = stack.last() {
                                call_graph
                                    .entry(sname_low.clone())
                                    .or_default()
                                    .push(target.to_ascii_lowercase());
                                all_refs.push((
                                    script.name.clone(),
                                    pc,
                                    inst.a1,
                                    "script",
                                    target.clone(),
                                ));
                            }
                        }
                        58 => {
                            // SC_58(btn_id, dx, dy, sx, sy, w, h, script_name, mode)
                            if stack.len() >= 2 {
                                if let Some(Some(target)) = stack.get(stack.len() - 2) {
                                    call_graph
                                        .entry(sname_low.clone())
                                        .or_default()
                                        .push(target.to_ascii_lowercase());
                                    all_refs.push((
                                        script.name.clone(),
                                        pc,
                                        inst.a1,
                                        "script",
                                        target.clone(),
                                    ));
                                }
                            }
                        }
                        18 | 19 | 135 => {
                            if let Some(Some(img)) = stack.last() {
                                all_refs.push((
                                    script.name.clone(),
                                    pc,
                                    inst.a1,
                                    "image",
                                    img.clone(),
                                ));
                            }
                        }
                        48 => {
                            // SC_48(ch, sound_name, is_loop)
                            if stack.len() >= 2 {
                                if let Some(Some(snd)) = stack.get(stack.len() - 2) {
                                    all_refs.push((
                                        script.name.clone(),
                                        pc,
                                        inst.a1,
                                        "sound_or_bgm",
                                        snd.clone(),
                                    ));
                                }
                            }
                        }
                        44 => {
                            // 5 参带语音: SC_44(win, voice_name, text, 3, msg_id)
                            if stack.len() >= 5 {
                                if let Some(Some(voice)) = stack.get(stack.len() - 4) {
                                    if !voice.is_empty() && voice != "0" {
                                        all_refs.push((
                                            script.name.clone(),
                                            pc,
                                            inst.a1,
                                            "voice",
                                            voice.clone(),
                                        ));
                                    }
                                }
                            }
                        }
                        _ => {}
                    }

                    stack.clear();
                    stack.push(None);
                }
            }
        }
    }

    // 从入口点 INIT 和右键菜单 RCLICK 计算可达脚本集
    let mut reachable_scripts = BTreeSet::new();
    let mut queue: Vec<String> = vec!["init".into(), "rclick".into()];
    while let Some(cur) = queue.pop() {
        if reachable_scripts.insert(cur.clone()) {
            if let Some(nexts) = call_graph.get(&cur) {
                for nxt in nexts {
                    if !reachable_scripts.contains(nxt) {
                        queue.push(nxt.clone());
                    }
                }
            }
        }
    }

    let all_script_set: HashSet<String> = snx_names
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let unreachable_scripts: BTreeSet<String> = all_script_set
        .into_iter()
        .filter(|s| !reachable_scripts.contains(s))
        .collect();

    // 校验所有资产引用
    let mut reachable_missing_assets = Vec::new();
    let mut dead_or_legacy_missing_assets = Vec::new();

    for (script, pc, syscall_id, asset_kind, asset_name) in all_refs {
        let exists = match asset_kind {
            "script" => vfs.has_script(&asset_name),
            "image" => vfs.has_image(&asset_name),
            "voice" => vfs.has_sound(&asset_name),
            "sound_or_bgm" => vfs.has_sound(&asset_name) || vfs.has_bgm(&asset_name),
            _ => true,
        };
        if !exists {
            let s_low = script.to_ascii_lowercase();
            let a_low = asset_name.to_ascii_lowercase();
            let is_reachable = reachable_scripts.contains(&s_low);
            let is_legacy_ocm =
                s_low == "_ocm" && LEGACY_MISSING_OCM_IMAGES.contains(&a_low.as_str());

            let item = MissingAssetRef {
                script,
                pc,
                syscall_id,
                asset_kind,
                asset_name,
                is_reachable_script: is_reachable,
            };
            if is_reachable && !is_legacy_ocm {
                reachable_missing_assets.push(item);
            } else {
                dead_or_legacy_missing_assets.push(item);
            }
        }
    }

    Ok(FullScriptAudit {
        total_scripts,
        total_instructions,
        unique_opcodes,
        unique_syscalls,
        opcode_counts,
        syscall_counts,
        reachable_scripts,
        unreachable_scripts,
        reachable_missing_assets,
        dead_or_legacy_missing_assets,
    })
}
