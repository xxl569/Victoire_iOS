//! `lcse10_godot` —— 《機動娼艦ヴィクトワール》Godot 4.3 GDExtension (`cdylib` + `staticlib`) 安全桥接层
//!
//! 严格遵守架构红线：
//! - 导出 `gdext_rust_init`（兼容 Windows `.dll` 与 iOS `aarch64-apple-ios` 静态库 `-Wl,-u,_gdext_rust_init`）；
//! - 所有暴露给 GDScript 的 `#[func]` 统一包裹 `std::panic::catch_unwind` 防火墙；
//! - 严格单向数据流（No Double State），Rust `Lcse10Vm` 为全生命周期唯一真相源，按 Dirty Flags 增量同步 14 槽位贴图；
//! - 零 `memmap2`、零子进程，全盘资产通过定位读直传 Godot。

mod engine_node;

use godot::prelude::*;

struct Lcse10Extension;

#[gdextension]
unsafe impl ExtensionLibrary for Lcse10Extension {}
