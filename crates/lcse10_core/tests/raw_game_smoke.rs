//! 针对只读原盘 `U:\anti\yz\raw_games\機動娼艦ヴィクトワール` 的全量集成冒烟与核心状态闭环测试
//!
//! 严守红线：只读挂载原盘，所有临时存档仅写入系统临时目录并在测试结束后清理。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcse10_core::compositing::{load_composited_image, TextureLruCache};
use lcse10_core::save::{SaveManager, SaveSlotKind};
use lcse10_core::snx::{audit_all_scripts, Necemem};
use lcse10_core::text::{UIF_SOURCE_CHARS, UIF_TARGET_CHARS};
use lcse10_core::vfs::Vfs;
use lcse10_core::vm::{Lcse10Vm, VmEvent, VmSuspend};

const RAW_GAME_DIR: &str = r"U:\anti\yz\raw_games\機動娼艦ヴィクトワール";
const FALLBACK_IOS_ASSETS_DIR: &str = r"U:\anti\yz\raw_games\1";

fn open_raw_vfs() -> Option<Arc<Vfs>> {
    for candidate in [RAW_GAME_DIR, FALLBACK_IOS_ASSETS_DIR] {
        let p = Path::new(candidate);
        if p.exists() {
            return Some(Arc::new(Vfs::open(p).expect("挂载只读原盘 VFS 不应失败")));
        }
    }
    None
}

fn temp_save_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "victoire_lcse10_core_{tag}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn raw_game_vfs_dual_key_necemem_and_uif_exact_parity() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    // 1. 资产统计与 BYOA 必备校验
    let report = vfs.mount_report();
    assert!(report.is_complete(), "缺失文件: {:?}", report.missing_files);
    assert_eq!(report.script_count, 115); // 1 NECEMEM + 114 SNX
    assert_eq!(report.image_count, 1108);
    assert_eq!(report.sound_count, 8874);
    assert_eq!(report.bgm_count, 11);
    assert!(vfs.font_path().is_some());

    // 2. CHUI 同名双键碰撞验证（type=1 SNX 与 type=3 PNG 互不覆盖）
    assert!(vfs.has_script("CHUI"));
    assert!(vfs.has_image("CHUI"));
    let chui_png = vfs.read_image_raw("chui").unwrap();
    assert_eq!(&chui_png[..8], b"\x89PNG\r\n\x1a\n");
    let chui_snx = vfs.read_script_raw("chui").unwrap();
    assert_ne!(&chui_snx[..8], b"\x89PNG\r\n\x1a\n");

    // 3. APFS 大小写无关外置 BGM 验证
    for i in 1..=11 {
        let upper = format!("BGM{i:02}");
        let lower = format!("bgm{i:02}.ogg");
        assert!(vfs.has_bgm(&upper));
        assert!(vfs.has_bgm(&lower));
    }
    let bgm01 = vfs.read_bgm_raw("BGM01").unwrap();
    assert_eq!(&bgm01[..4], b"OggS");

    // 4. NECEMEM 8 池尺寸精确验证
    let necemem = Necemem::parse_encrypted(&vfs.read_script_raw("NECEMEM").unwrap()).unwrap();
    assert_eq!(necemem.n_int, 151);
    assert_eq!(necemem.n_bool, 19);
    assert_eq!(necemem.n_str, 0);
    assert_eq!(necemem.n_const_int, 120);
    assert_eq!(necemem.n_common_int, 888);
    assert_eq!(necemem.n_common_bool, 30_598);

    // 5. 若存在原盘 uif_config.json，核验 1,023 对字符置换 100% 字节级一致
    let uif_path = Path::new(RAW_GAME_DIR).join("uif_config.json");
    if uif_path.is_file() {
        let uif_json_raw = fs::read_to_string(&uif_path).unwrap();
        let uif_json: serde_json::Value = serde_json::from_str(&uif_json_raw).unwrap();
        let src = uif_json["character_substitution"]["source_characters"]
            .as_str()
            .unwrap();
        let dst = uif_json["character_substitution"]["target_characters"]
            .as_str()
            .unwrap();
        assert_eq!(UIF_SOURCE_CHARS, src);
        assert_eq!(UIF_TARGET_CHARS, dst);
    }
}

#[test]
fn raw_game_full_114_snx_static_audit_zero_unknown_and_zero_missing() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    let audit = audit_all_scripts(&vfs).expect("全量 114 SNX 静态解析必须 0 未知 Opcode / 0 未知 Syscall");
    assert_eq!(audit.total_scripts, 114);
    assert_eq!(audit.total_instructions, 307_810);
    assert_eq!(audit.unique_opcodes.len(), 19);
    assert_eq!(audit.unique_syscalls.len(), 95);
    assert!(
        audit.reachable_missing_assets.is_empty(),
        "可达剧情脚本存在缺失资产引用: {:?}",
        audit.reachable_missing_assets
    );
    println!(
        "[AUDIT PASS] scripts={}, instructions={}, opcodes={}, syscalls={}, reachable={}, dead_or_legacy_refs={}",
        audit.total_scripts,
        audit.total_instructions,
        audit.unique_opcodes.len(),
        audit.unique_syscalls.len(),
        audit.reachable_scripts.len(),
        audit.dead_or_legacy_missing_assets.len()
    );
}

#[test]
fn raw_game_compositing_mismatched_mask_and_rgba_lru() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };

    // 1. 异尺 Mask 排雷验证：_RCMENUCHIP (540x560) + _RCMENUCHIPMSK (819x626)
    let (rc_img, rc_meta) =
        load_composited_image(&vfs, "_RCMENUCHIP", Some("_RCMENUCHIPMSK")).unwrap();
    let meta = rc_meta.unwrap();
    assert!(meta.was_mismatched_size);
    assert_eq!((meta.base_width, meta.base_height), (540, 560));
    assert_eq!((meta.mask_width, meta.mask_height), (819, 626));
    assert_eq!((rc_img.width, rc_img.height), (540, 560));
    assert_eq!(rc_img.byte_len(), 540 * 560 * 4);
    // _RCMENUCHIPMSK 全为 0 -> 反相后 alpha 全为 255
    assert_eq!(rc_img.get_pixel(0, 0).unwrap()[3], 255);
    assert_eq!(rc_img.get_pixel(539, 559).unwrap()[3], 255);

    // 2. 立绘反相灰度 Mask 验证：T_LIE01A + T_LIEA_M (350x600)
    let (tachie, t_meta) = load_composited_image(&vfs, "t_lie01a", Some("t_liea_m")).unwrap();
    assert!(!t_meta.unwrap().was_mismatched_size);
    assert_eq!((tachie.width, tachie.height), (350, 600));
    assert_eq!(tachie.get_pixel(0, 0).unwrap()[3], 0); // 背景角全透
    assert_eq!(tachie.get_pixel(175, 300).unwrap()[3], 255); // 人物中心不透明

    // 3. 主对话框 10 档透明度 Mask 极性单调验证
    let (msg1, _) = load_composited_image(&vfs, "_MAINMSG", Some("_MAINMSGMASK1")).unwrap();
    let (msg10, _) = load_composited_image(&vfs, "_MAINMSG", Some("_MAINMSGMASK10")).unwrap();
    let a1 = msg1.get_pixel(400, 100).unwrap()[3];
    let a10 = msg10.get_pixel(400, 100).unwrap()[3];
    assert_ne!(a1, a10, "不同透明档位对话框中心 Alpha 应明显区分");

    // 4. 精准 RGBA 字节计账 LRU 验证（上限 4 MiB，仅能容纳 2 张 800x600=1.92MB 图）
    let mut cache = TextureLruCache::new(4 * 1024 * 1024);
    let _ = cache.get_or_load(&vfs, "BG05", None).unwrap();
    let _ = cache.get_or_load(&vfs, "BG14", None).unwrap();
    assert_eq!(cache.current_bytes(), 2 * 800 * 600 * 4);
    let _ = cache.get_or_load(&vfs, "BG15", None).unwrap();
    assert!(cache.current_bytes() <= 4 * 1024 * 1024);
    assert_eq!(cache.len(), 2);
}

#[test]
fn raw_game_end_to_end_lifecycle_rclick_save_choice_backlog_gallery() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };
    let save_dir = temp_save_dir("e2e");
    let mgr = SaveManager::new(&save_dir).unwrap();
    let mut vm = Lcse10Vm::new(Arc::clone(&vfs), Some(mgr)).unwrap();

    // ---------- 1. 冷启动：INIT（跳过桌面全屏弹窗）-> LIQUID -> CHUI -> _TITLE (3 项) ----------
    let s = vm.step_until_suspend(20_000).unwrap().clone();
    assert_eq!(s, VmSuspend::WaitTime { ms: 2000, skippable: true }); // LIQUID 停 2s
    assert_eq!(vm.window_title(), "機动娼舰ヴィクトワール");

    vm.advance_click().unwrap();
    let s = vm.step_until_suspend(20_000).unwrap().clone();
    assert_eq!(s, VmSuspend::WaitTime { ms: 3000, skippable: true }); // CHUI 停 3s

    vm.advance_click().unwrap();
    let s = vm.step_until_suspend(20_000).unwrap().clone();
    assert_eq!(s, VmSuspend::WaitTime { ms: 1000, skippable: true }); // 黑屏 1s

    vm.advance_click().unwrap();
    let s = vm.step_until_suspend(20_000).unwrap().clone();
    assert_eq!(s, VmSuspend::WaitTime { ms: 500, skippable: true }); // _TITLE 淡入停 500ms

    vm.advance_click().unwrap();
    let s = vm.step_until_suspend(20_000).unwrap().clone();
    assert_eq!(s, VmSuspend::WaitClickableMap { allow_cancel: false });
    assert_eq!(vm.current_script().to_ascii_lowercase(), "_title");
    assert_eq!(vm.stage().clickable_map.as_ref().unwrap().items.len(), 3); // 未通关态 3 项

    // 标题页调用 auto_save 不应写入（严禁覆写剧情自动存档）
    assert!(vm.auto_save(None).unwrap().is_none());

    // ---------- 2. 新游戏 -> SC 106(12) -> 序章 00 -> 履历/语音重播 -> 首处 SC 79 选择支 ----------
    vm.drain_events();
    vm.click_map_item(0).unwrap(); // 点「开始新游戏」
    let s = vm.step_until_suspend(20_000).unwrap().clone();
    assert_eq!(s, VmSuspend::WaitTime { ms: 2000, skippable: true });
    let events = vm.drain_events();
    assert!(
        events.iter().any(|e| matches!(e, VmEvent::LayerCleared(12))),
        "离开标题进入新游戏必须触发 SC_106(12) LayerCleared"
    );

    // 推进序章 00 + A0，验证首句简体文本、语音重播、履历与第 1 处 SC 79 选择支
    vm.advance_click().unwrap();
    let mut saw_first_line = false;
    let mut saw_voice = false;
    let mut reached_choice = false;
    for _ in 0..500 {
        let st = vm.step_until_suspend(50_000).unwrap().clone();
        match st {
            VmSuspend::WaitMessage {
                ref text,
                ref voice,
                ..
            } => {
                if !saw_first_line {
                    assert!(
                        text.contains("欧洲共和国"),
                        "首句应完成 1,023 对 UIF 简体置换，实际: {text}"
                    );
                    saw_first_line = true;
                }
                if voice.is_some() && !saw_voice {
                    saw_voice = true;
                    // 验证履历与语音重播闭环
                    assert!(!vm.backlog().is_empty());
                    vm.drain_events();
                    assert!(vm.replay_last_voice());
                    let re_ev = vm.drain_events();
                    assert!(re_ev
                        .iter()
                        .any(|e| matches!(e, VmEvent::AudioPlay { channel: 3, .. })));

                    // 打开再关闭履历模态，确认挂起态无损还原
                    let before_suspend = vm.suspend_state().clone();
                    vm.enter_backlog_modal();
                    assert_eq!(*vm.suspend_state(), VmSuspend::WaitBacklog);
                    vm.close_backlog();
                    assert_eq!(*vm.suspend_state(), before_suspend);
                }
                vm.advance_click().unwrap();
            }
            VmSuspend::WaitTime { .. } | VmSuspend::WaitClick { .. } => {
                vm.advance_click().unwrap();
            }
            VmSuspend::WaitChoice { ref choices, .. } => {
                assert_eq!(choices.len(), 2);
                assert!(choices[0].contains("套用技") || !choices[0].is_empty());
                assert!(!choices[1].is_empty());
                reached_choice = true;
                break;
            }
            other => panic!("序章推进遇到意外状态: {other:?}"),
        }
    }
    assert!(saw_first_line && saw_voice && reached_choice);

    // 选择第 0 项 -> 进入子脚本 A11 的第一句对白
    vm.choose(0).unwrap();
    let mut in_a11_msg = false;
    for _ in 0..50 {
        let st = vm.step_until_suspend(50_000).unwrap().clone();
        match st {
            VmSuspend::WaitMessage { .. } if vm.current_script().eq_ignore_ascii_case("A11") => {
                in_a11_msg = true;
                break;
            }
            VmSuspend::WaitTime { .. }
            | VmSuspend::WaitClick { .. }
            | VmSuspend::WaitMessage { .. } => {
                vm.advance_click().unwrap();
            }
            other => panic!("进入 A11 遇到意外状态: {other:?}"),
        }
    }
    assert!(in_a11_msg, "选择支 0 应进入子脚本 A11");
    assert!(
        !vm.call_stack().is_empty(),
        "A11 应为 __MAINSTREAM 压栈调用的子脚本帧"
    );

    let saved_script = vm.current_script().to_string();
    let saved_pc = vm.pc();
    let saved_stack = vm.call_stack().to_vec();
    let saved_suspend = vm.suspend_state().clone();

    // ---------- 3. RCLICK 进出 + 音量/透明 SC_135/全屏 SC_66 + RCSL 存读档 + SC_85 无损恢复 ----------
    assert!(vm.open_rclick_menu().unwrap());
    assert!(vm.is_in_rclick());
    let st = vm.step_until_suspend(50_000).unwrap().clone();
    assert_eq!(st, VmSuspend::WaitClickableMap { allow_cancel: true });
    assert_eq!(vm.stage().clickable_map.as_ref().unwrap().items.len(), 77);

    // 调低 BGM 音量到第 1 档（热区 0 -> COM[5] = 6）
    vm.click_map_item(0).unwrap();
    assert_eq!(
        *vm.step_until_suspend(20_000).unwrap(),
        VmSuspend::WaitClickableMap { allow_cancel: true }
    );
    assert_eq!(vm.common_int(5), 6);

    // 调节对话框透明第 1 档（热区 60 -> COM[15] = 0 + SC_135 穿透更新主舞台 masks[1]）
    vm.click_map_item(60).unwrap();
    assert_eq!(
        *vm.step_until_suspend(20_000).unwrap(),
        VmSuspend::WaitClickableMap { allow_cancel: true }
    );
    assert_eq!(vm.common_int(15), 0);

    // 切换全屏模式（热区 36 -> COM[0] = 1 + SC_66）
    vm.drain_events();
    vm.click_map_item(36).unwrap();
    assert_eq!(
        *vm.step_until_suspend(20_000).unwrap(),
        VmSuspend::WaitClickableMap { allow_cancel: true }
    );
    assert_eq!(vm.common_int(0), 1);
    assert!(vm
        .drain_events()
        .iter()
        .any(|e| matches!(e, VmEvent::ScreenModeChanged { mode: 1 })));

    // 点击 RCLICK 热区 72（SAVE）-> 进入 RCSL -> 挂起在 WaitSaveLoad 大卡片态
    vm.click_map_item(72).unwrap();
    let st = vm.step_until_suspend(50_000).unwrap().clone();
    assert_eq!(
        st,
        VmSuspend::WaitSaveLoad {
            is_save_mode: true,
            page: 0,
            allow_cancel: true
        }
    );

    // 选择第 0 格 -> 核验 \x04 变量内插弹窗 "No:0要保存吗？" -> 确认保存 -> "No:0已保存" -> 返回
    vm.save_load_select(0).unwrap();
    let st = vm.step_until_suspend(20_000).unwrap().clone();
    match st {
        VmSuspend::WaitConfirmDialog {
            ref message,
            dialog_type,
            ..
        } => {
            assert!(
                message.contains("No:0"),
                "确认弹窗必须完成 \\x04 整数变量内插，实际: {message}"
            );
            assert_eq!(dialog_type, 1);
        }
        other => panic!("期望保存确认弹窗，实际: {other:?}"),
    }
    vm.respond_confirm(true).unwrap();
    let st = vm.step_until_suspend(20_000).unwrap().clone();
    assert!(matches!(
        st,
        VmSuspend::WaitConfirmDialog { dialog_type: 0, .. }
    ));
    vm.respond_confirm(true).unwrap();
    assert!(matches!(
        vm.step_until_suspend(20_000).unwrap(),
        VmSuspend::WaitSaveLoad { .. }
    ));

    // 退出 RCSL（22=返回）-> 回到 RCLICK -> 点热区 74（返回游戏）触发 SC_85 SwitchObjectsRC()
    vm.save_load_select(22).unwrap();
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitClickableMap { allow_cancel: true }
    );
    vm.click_map_item(74).unwrap();
    vm.step_until_suspend(50_000).unwrap();

    // 校验 SC_85 无损恢复主舞台：脚本、PC、调用栈、挂起态 100% 还原，且 SC_135 修改的透明 Mask 已生效！
    assert!(!vm.is_in_rclick());
    assert_eq!(vm.current_script(), saved_script);
    assert_eq!(vm.pc(), saved_pc);
    assert_eq!(vm.call_stack(), saved_stack.as_slice());
    assert_eq!(*vm.suspend_state(), saved_suspend);
    assert_eq!(
        vm.stage().masks.get(1).and_then(|m| m.as_deref()),
        Some("_MainMsgMask1")
    );

    // 验证独立 QSave / AutoSave 并推进几句后再读回常规槽 0（子脚本压栈恢复验证！）
    vm.quick_save(None).unwrap();
    assert!(vm.auto_save(None).unwrap().is_some());
    for _ in 0..3 {
        vm.advance_click().unwrap();
        vm.step_until_suspend(50_000).unwrap();
    }
    assert_ne!(vm.pc(), saved_pc);

    vm.load_from_slot(SaveSlotKind::Normal(0)).unwrap();
    assert_eq!(vm.current_script(), saved_script);
    assert_eq!(vm.pc(), saved_pc);
    assert_eq!(vm.call_stack(), saved_stack.as_slice());
    assert_eq!(*vm.suspend_state(), saved_suspend);

    // ---------- 4. 一键全解锁 -> 6 项完整标题 -> CG(_OCM) / H回想(_OKM) / 音乐室(_OMM) / 重置 ----------
    vm.return_to_title_safe().unwrap();
    let unlocked = vm.unlock_all_gallery().unwrap();
    assert!(unlocked.cleared);
    assert_eq!(unlocked.cg_flags_unlocked, 792);
    assert_eq!(unlocked.scenes_unlocked, 63);

    // 进入 6 项完整态标题
    vm.step_until_suspend(50_000).unwrap(); // 500ms 停顿
    vm.advance_click().unwrap();
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitClickableMap {
            allow_cancel: false
        }
    );
    assert_eq!(vm.stage().clickable_map.as_ref().unwrap().items.len(), 6);

    // (a) CG 鉴赏 _OCM：进入第 0 组连点浏览全部差分并安全跳过原盘缺失的 e_a11_1_07
    vm.click_map_item(3).unwrap();
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitClickableMap {
            allow_cancel: false
        }
    );
    assert_eq!(vm.current_script().to_ascii_lowercase(), "_ocm");
    vm.click_map_item(0).unwrap(); // 点第 0 组 CG
    let mut cg_clicks = 0usize;
    loop {
        match vm.step_until_suspend(50_000).unwrap().clone() {
            VmSuspend::WaitClick { timeout_ms: None } => {
                cg_clicks += 1;
                vm.advance_click().unwrap();
            }
            VmSuspend::WaitClickableMap { .. } => break,
            other => panic!("_OCM 差分浏览遇到意外状态: {other:?}"),
        }
    }
    // 第 0 组共 10 条（含 1 条原盘已删图 e_a11_1_07 被安全跳过），应流畅点完 9 张差分自动回鉴赏页！
    assert_eq!(cg_clicks, 9);
    // 点返回（热区 22）回标题
    vm.click_map_item(22).unwrap();
    vm.step_until_suspend(50_000).unwrap(); // 标题 500ms
    vm.advance_click().unwrap();
    vm.step_until_suspend(50_000).unwrap();

    // (b) H 回想 _OKM：验证 B[17] 标记隔离、翻到第 4 页验证 63 幕完整解锁并退出
    vm.click_map_item(4).unwrap();
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitClickableMap {
            allow_cancel: false
        }
    );
    assert_eq!(vm.current_script().to_ascii_lowercase(), "_okm");
    assert!(vm.bool_var(17));
    // 连续点 3 次「下一页」（热区 21）抵达第 4 页（3 幕回想 + 3 导航 = 6 热区）
    for _ in 0..3 {
        vm.click_map_item(21).unwrap();
        vm.step_until_suspend(50_000).unwrap();
    }
    let page4_items = &vm.stage().clickable_map.as_ref().unwrap().items;
    assert_eq!(page4_items.len(), 6);
    assert!(page4_items[0].enabled && page4_items[1].enabled && page4_items[2].enabled);
    // 点返回（第 4 页热区 5）回标题
    vm.click_map_item(5).unwrap();
    vm.step_until_suspend(50_000).unwrap();
    vm.advance_click().unwrap();
    vm.step_until_suspend(50_000).unwrap();
    assert!(!vm.bool_var(17));

    // (c) 音乐室 _OMM：试播 BGM01 与 BGM11，退出时核验停播与 SC_106(12) 释放
    vm.click_map_item(5).unwrap();
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitClickableMap {
            allow_cancel: false
        }
    );
    assert_eq!(vm.current_script().to_ascii_lowercase(), "_omm");
    vm.drain_events();
    vm.click_map_item(0).unwrap(); // BGM01
    vm.step_until_suspend(50_000).unwrap();
    assert!(vm.drain_events().iter().any(|e| matches!(
        e,
        VmEvent::AudioPlay {
            channel: 0,
            is_bgm: true,
            ..
        }
    )));
    vm.click_map_item(10).unwrap(); // BGM11
    vm.step_until_suspend(50_000).unwrap();
    vm.drain_events();
    vm.click_map_item(11).unwrap(); // 返回标题
    vm.step_until_suspend(50_000).unwrap();
    let omm_exit_events = vm.drain_events();
    assert!(omm_exit_events
        .iter()
        .any(|e| matches!(e, VmEvent::AudioStop { channel: 0 })));
    assert!(omm_exit_events
        .iter()
        .any(|e| matches!(e, VmEvent::LayerCleared(12))));

    // (d) 一键重置鉴赏与已读进度：保留玩家音量设置（COM[5] == 6），且手动槽 0 完好无损
    let reset = vm.reset_gallery_and_read().unwrap();
    assert!(!reset.cleared);
    assert_eq!(reset.cg_flags_unlocked, 0);
    assert_eq!(reset.scenes_unlocked, 0);
    assert_eq!(vm.common_int(5), 6);
    assert!(vm.list_save_slots()[0].exists);

    // (e) 从标题页进入 _LOADATTITLE -> 翻页 (20/21) -> 加载槽 0 (SC_96) -> 完整恢复 A11 子脚本舞台！
    vm.return_to_title_safe().unwrap();
    vm.step_until_suspend(50_000).unwrap(); // 标题 500ms
    vm.advance_click().unwrap();
    vm.step_until_suspend(50_000).unwrap();
    assert_eq!(vm.stage().clickable_map.as_ref().unwrap().items.len(), 3); // 重置后已退回 3 项标题
    vm.click_map_item(1).unwrap(); // 点击「继续读取」进入 _LOADATTITLE
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitSaveLoad {
            is_save_mode: false,
            page: 0,
            allow_cancel: true
        }
    );
    // 翻下一页 -> page 1，再翻上一页 -> page 0
    vm.save_load_select(20).unwrap();
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitSaveLoad {
            is_save_mode: false,
            page: 1,
            allow_cancel: true
        }
    );
    vm.save_load_select(21).unwrap();
    assert_eq!(
        *vm.step_until_suspend(50_000).unwrap(),
        VmSuspend::WaitSaveLoad {
            is_save_mode: false,
            page: 0,
            allow_cancel: true
        }
    );
    // 选槽 0 -> 确认加载 -> SC_96(0) 恢复 A11 子脚本现场
    vm.save_load_select(0).unwrap();
    assert!(matches!(
        vm.step_until_suspend(20_000).unwrap(),
        VmSuspend::WaitConfirmDialog { dialog_type: 1, .. }
    ));
    vm.respond_confirm(true).unwrap();
    vm.step_until_suspend(50_000).unwrap();
    assert_eq!(vm.current_script(), saved_script);
    assert_eq!(vm.pc(), saved_pc);
    assert_eq!(vm.call_stack(), saved_stack.as_slice());

    // (f) 继续推进 A11 直至命中 H 场景 SC_132 立体声 Pan 与规则/交叉转场事件
    let mut saw_pan = false;
    let mut saw_rule_or_crossfade = false;
    for _ in 0..2000 {
        vm.drain_events();
        match vm.suspend_state().clone() {
            VmSuspend::WaitMessage { .. }
            | VmSuspend::WaitTime { .. }
            | VmSuspend::WaitClick { .. } => {
                vm.advance_click().unwrap();
            }
            VmSuspend::WaitChoice { .. } => {
                vm.choose(0).unwrap();
            }
            _ => break,
        }
        vm.step_until_suspend(50_000).unwrap();
        for ev in vm.drain_events() {
            match ev {
                VmEvent::AudioPanChanged { .. } => saw_pan = true,
                VmEvent::Transition(lcse10_core::vm::TransitionKind::RuleMask { .. })
                | VmEvent::Transition(lcse10_core::vm::TransitionKind::Crossfade { .. }) => {
                    saw_rule_or_crossfade = true;
                }
                _ => {}
            }
        }
        if saw_pan && saw_rule_or_crossfade {
            break;
        }
    }
    assert!(saw_pan, "A11 推进过程应命中 SC_132 立体声声像 Pan 事件");
    assert!(saw_rule_or_crossfade, "A11 推进过程应命中转场事件");

    let _ = fs::remove_dir_all(&save_dir);
}

#[test]
fn raw_game_parallel_all_png_and_ogg_magic_headers_zero_corrupt() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };
    let imgs = vfs.list_image_names();
    let snds = vfs.list_sound_names();
    assert_eq!(imgs.len(), 1108);
    assert_eq!(snds.len(), 8874);

    // 多线程并行对全盘 1,108 张 PNG 与 8,874 条 OGG 做零抽样头校验（验证定位读并发安全性）
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let bad_png: usize = std::thread::scope(|s| {
        let mut hs = Vec::new();
        for chunk in imgs.chunks(imgs.len().div_ceil(threads)) {
            let vfs_ref = &vfs;
            hs.push(s.spawn(move || {
                chunk
                    .iter()
                    .filter(|name| {
                        vfs_ref
                            .main_pack()
                            .get(lcse10_core::vfs::EntryType::Image, name)
                            .and_then(|e| {
                                vfs_ref.main_pack().read_slice(e.offset, e.length.min(8)).ok()
                            })
                            .map(|b| b.len() < 8 || &b[..8] != b"\x89PNG\r\n\x1a\n")
                            .unwrap_or(true)
                    })
                    .count()
            }));
        }
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(bad_png, 0, "全盘 1,108 张 PNG 必须 0 损坏");

    let bad_ogg: usize = std::thread::scope(|s| {
        let mut hs = Vec::new();
        for chunk in snds.chunks(snds.len().div_ceil(threads)) {
            let vfs_ref = &vfs;
            hs.push(s.spawn(move || {
                chunk
                    .iter()
                    .filter(|name| {
                        vfs_ref
                            .sound_pack()
                            .get(lcse10_core::vfs::EntryType::Sound, name)
                            .and_then(|e| {
                                vfs_ref.sound_pack().read_slice(e.offset, e.length.min(4)).ok()
                            })
                            .map(|b| b.len() < 4 || &b[..4] != b"OggS")
                            .unwrap_or(true)
                    })
                    .count()
            }));
        }
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(bad_ogg, 0, "全盘 8,874 条 SoundPackSEVo OGG 必须 0 损坏");
}

#[test]
fn raw_game_return_to_title_from_rclick_and_backlog_autosave_regression() {
    let Some(vfs) = open_raw_vfs() else {
        return;
    };
    let save_dir = temp_save_dir("rclick_title_blackscreen_reg");
    let mgr = SaveManager::new(&save_dir).unwrap();
    let mut vm = Lcse10Vm::new(Arc::clone(&vfs), Some(mgr)).unwrap();

    // 1. 抵达标题并首次进入新游戏，推进至序章首句对白
    for _ in 0..10 {
        vm.step_until_suspend(20_000).unwrap();
        if vm.current_script().eq_ignore_ascii_case("_title")
            && matches!(vm.suspend_state(), VmSuspend::WaitClickableMap { .. })
        {
            break;
        }
        vm.advance_click().unwrap();
    }
    assert_eq!(vm.current_script().to_ascii_lowercase(), "_title");
    vm.click_map_item(0).unwrap(); // 开始新游戏
    for _ in 0..30 {
        let st = vm.step_until_suspend(20_000).unwrap().clone();
        if matches!(st, VmSuspend::WaitMessage { .. }) {
            break;
        }
        vm.advance_click().unwrap();
    }
    assert!(matches!(vm.suspend_state(), VmSuspend::WaitMessage { .. }));

    // 2. 打开 RCLICK 设置页 -> 调低对话框透明档位 -> 切「全部快进」(热区70) -> 点「返回标题」(热区75) -> 确认返回！
    assert!(vm.open_rclick_menu().unwrap());
    vm.step_until_suspend(50_000).unwrap();
    vm.click_map_item(60).unwrap(); // 调整透明遮罩 _MainMsgMask1
    vm.step_until_suspend(20_000).unwrap();
    vm.click_map_item(70).unwrap(); // 开启全部快进 COM[4] = 1
    vm.step_until_suspend(20_000).unwrap();
    assert_eq!(vm.common_int(4), 1);

    vm.click_map_item(75).unwrap(); // 返回标题（触发 SC_77 确认框 -> SC_18(1, bg_black) -> SC_92）
    let st = vm.step_until_suspend(50_000).unwrap().clone();
    if matches!(st, VmSuspend::WaitConfirmDialog { .. }) {
        vm.respond_confirm(true).unwrap();
        vm.step_until_suspend(50_000).unwrap();
    }
    for _ in 0..8 {
        if vm.current_script().eq_ignore_ascii_case("_title")
            && matches!(vm.suspend_state(), VmSuspend::WaitClickableMap { .. })
        {
            break;
        }
        vm.advance_click().unwrap();
        vm.step_until_suspend(50_000).unwrap();
    }
    assert_eq!(vm.current_script().to_ascii_lowercase(), "_title");

    // 3. 第二次从标题点击「开始新游戏」进入序章 00.SNX：
    // 严禁出现 layer 1 = bg_black 盖死全屏或 text_windows[0].visible == false 的黑屏无字缺陷！
    vm.click_map_item(0).unwrap();
    for _ in 0..30 {
        let st = vm.step_until_suspend(50_000).unwrap().clone();
        if matches!(st, VmSuspend::WaitMessage { .. }) {
            break;
        }
        vm.advance_click().unwrap();
    }
    assert!(matches!(vm.suspend_state(), VmSuspend::WaitMessage { .. }));
    let layer1 = &vm.stage().layers[1];
    assert_eq!(
        layer1.image_name.as_deref().map(|s| s.to_ascii_lowercase()),
        Some("_mainmsg".to_string()),
        "回标题再进新游戏后 layer 1 必须是 _MainMsg，绝不能残留 RCLICK 的 bg_black！"
    );
    assert!(layer1.visible, "layer 1 (_MainMsg) 必须可见");
    assert_eq!(
        vm.stage().masks.get(1).and_then(|m| m.as_deref()),
        Some("_MainMsgMask1"),
        "用户在设置页调过的对话框透明度遮罩必须保留"
    );
    assert!(
        vm.stage().text_windows.first().map(|tw| tw.visible).unwrap_or(false),
        "text_windows[0].visible 必须为 true，绝不能丢失文本窗导致黑屏无字！"
    );
    assert!(vm.is_in_story_reading());

    // 4. 验证全部快进 (COM[4]==1) 可连续跳过未读句
    vm.toggle_skip_mode();
    assert!(vm.skip_mode());
    let pc_before = vm.pc();
    assert!(vm.advance_automated().unwrap());
    vm.step_until_suspend(20_000).unwrap();
    assert!(vm.skip_mode(), "开启全部快进后推进未读句不应自动熄灭 skip_mode");
    assert_ne!(vm.pc(), pc_before);
    vm.set_skip_mode(false);

    // 5. 验证在履历模态打开期间触发 AutoSave，读档恢复后绝不落盘 WaitBacklog 导致卡死
    vm.enter_backlog_modal();
    assert_eq!(*vm.suspend_state(), VmSuspend::WaitBacklog);
    assert!(vm.auto_save(None).unwrap().is_some());
    vm.close_backlog();
    assert!(matches!(vm.suspend_state(), VmSuspend::WaitMessage { .. }));

    vm.load_from_slot(SaveSlotKind::Auto).unwrap();
    assert!(
        matches!(vm.suspend_state(), VmSuspend::WaitMessage { .. }),
        "履历态 AutoSave 读档后必须恢复为底层 WaitMessage 而非 WaitBacklog！"
    );

    // 6. 验证纯 CPU 缩略图编码 + 转场旧帧合成 + 旧版黑屏坏档自动自愈
    let thumb_png = vm.render_stage_thumbnail_png(160, 120);
    assert!(thumb_png.len() > 100 && &thumb_png[..8] == b"\x89PNG\r\n\x1a\n");

    let mut broken_snap = vm.capture_snapshot();
    broken_snap.stage.layers.truncate(2);
    broken_snap.stage.layers[1].image_name = Some("bg_black".to_string());
    broken_snap.stage.layers[1].x = 0;
    broken_snap.stage.layers[1].y = 0;
    broken_snap.stage.text_windows.clear();
    broken_snap.stage.masks.truncate(1);
    vm.restore_snapshot(broken_snap).unwrap();
    assert_eq!(
        vm.stage().layers[1]
            .image_name
            .as_deref()
            .map(|s| s.to_ascii_lowercase()),
        Some("_mainmsg".to_string()),
        "读入旧版黑屏坏档时必须自动自愈 layer 1 为 _MainMsg！"
    );
    assert!(
        vm.stage()
            .text_windows
            .first()
            .map(|tw| tw.visible)
            .unwrap_or(false),
        "读入旧版黑屏坏档时必须自动自愈 text_windows[0].visible = true！"
    );

    let _ = fs::remove_dir_all(&save_dir);
}
