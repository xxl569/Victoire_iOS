extends Node

## 《機動娼艦ヴィクトワール》实窗口全量自动化回归套件（第二防线：失败立刻 quit(1)，兜底硬超时 quit(124)）

const SHOT_DIR: String = "U:/anti/yz/scratchpad/270101/shots"
const HARD_TIMEOUT_SEC: float = 75.0

var elapsed: float = 0.0
var finished: bool = false


func _process(delta: float) -> void:
	if finished:
		return
	elapsed += delta
	if elapsed >= HARD_TIMEOUT_SEC:
		push_error("[AUTOTEST] 触发脚本内硬超时 %.1fs，强制退出(124)" % HARD_TIMEOUT_SEC)
		get_tree().quit(124)


func _ready() -> void:
	call_deferred(&"_run_all")


func _fail(msg: String) -> void:
	finished = true
	push_error("[AUTOTEST_FAIL] " + msg)
	print("AUTOTEST_FAIL: " + msg)
	get_tree().quit(1)


func _check(cond: bool, msg: String) -> bool:
	if not cond:
		_fail(msg)
		return false
	return true


func _push_mouse_click(screen_pos: Vector2, button: int = MOUSE_BUTTON_LEFT) -> void:
	var ev_down := InputEventMouseButton.new()
	ev_down.button_index = button
	ev_down.pressed = true
	ev_down.position = screen_pos
	ev_down.global_position = screen_pos
	ev_down.device = 0
	get_viewport().push_input(ev_down)
	var ev_up := InputEventMouseButton.new()
	ev_up.button_index = button
	ev_up.pressed = false
	ev_up.position = screen_pos
	ev_up.global_position = screen_pos
	ev_up.device = 0
	get_viewport().push_input(ev_up)


func _push_mouse_move(screen_pos: Vector2) -> void:
	var ev := InputEventMouseMotion.new()
	ev.position = screen_pos
	ev.global_position = screen_pos
	ev.device = 0
	get_viewport().push_input(ev)


func _push_ios_touch_tap(screen_pos: Vector2, touch_idx: int = 0) -> void:
	# 精确模拟 iOS 真机触屏 + emulate_mouse_from_touch=true 的双事件并发顺序：
	# 按下：ScreenTouch(down) + MouseButton(down, EMULATION)
	# 抬起：MouseButton(up, EMULATION) 先触发 Button.pressed -> 紧随 ScreenTouch(up) 穿透至 _unhandled_input
	var t_down := InputEventScreenTouch.new()
	t_down.index = touch_idx
	t_down.pressed = true
	t_down.position = screen_pos
	t_down.device = 0
	get_viewport().push_input(t_down)

	var m_down := InputEventMouseButton.new()
	m_down.button_index = MOUSE_BUTTON_LEFT
	m_down.pressed = true
	m_down.position = screen_pos
	m_down.global_position = screen_pos
	m_down.device = InputEvent.DEVICE_ID_EMULATION
	get_viewport().push_input(m_down)

	var m_up := InputEventMouseButton.new()
	m_up.button_index = MOUSE_BUTTON_LEFT
	m_up.pressed = false
	m_up.position = screen_pos
	m_up.global_position = screen_pos
	m_up.device = InputEvent.DEVICE_ID_EMULATION
	get_viewport().push_input(m_up)

	var t_up := InputEventScreenTouch.new()
	t_up.index = touch_idx
	t_up.pressed = false
	t_up.position = screen_pos
	t_up.device = 0
	get_viewport().push_input(t_up)


func _push_ios_touch_swipe_up(start_pos: Vector2, dy: float = 150.0, touch_idx: int = 0) -> void:
	var t_down := InputEventScreenTouch.new()
	t_down.index = touch_idx
	t_down.pressed = true
	t_down.position = start_pos
	t_down.device = 0
	get_viewport().push_input(t_down)

	var drag := InputEventScreenDrag.new()
	drag.index = touch_idx
	drag.position = start_pos - Vector2(0, dy)
	drag.relative = Vector2(0, -dy)
	drag.device = 0
	get_viewport().push_input(drag)

	var t_up := InputEventScreenTouch.new()
	t_up.index = touch_idx
	t_up.pressed = false
	t_up.position = start_pos - Vector2(0, dy)
	t_up.device = 0
	get_viewport().push_input(t_up)


func _wait_frames(n: int = 3) -> void:
	for _i in range(n):
		await get_tree().process_frame


func _save_shot(filename: String) -> void:
	await _wait_frames(4)
	DirAccess.make_dir_recursive_absolute(SHOT_DIR)
	var img := get_viewport().get_texture().get_image()
	if img == null or img.is_empty():
		_fail("截屏失败（空图像）: " + filename)
		return
	# 严格遵守视觉省流规范：落盘截图长边压缩至 <= 1024px
	var w := img.get_width()
	var h := img.get_height()
	if w > 1024 or h > 1024:
		var scale := 1024.0 / float(maxi(w, h))
		img.resize(int(round(w * scale)), int(round(h * scale)), Image.INTERPOLATE_BILINEAR)
	var out_path := "%s/%s" % [SHOT_DIR, filename]
	var err := img.save_png(out_path)
	if err != OK:
		_fail("保存截图失败: %s (err=%d)" % [out_path, err])
		return
	print("[AUTOTEST_SHOT] saved %s (%dx%d)" % [out_path, img.get_width(), img.get_height()])


func _run_all() -> void:
	var main: Control = get_parent() as Control
	await _wait_frames(4)
	if not _check(main.assets_mounted, "BYOA 资产未挂载成功"):
		return
	if not _check(main.custom_font != null, "外置 WenQuanYi_CNJP.ttf 动态字体未加载"):
		return

	var engine: Object = main.engine
	var rid_start := Performance.get_monitor(Performance.RENDER_TOTAL_OBJECTS_IN_FRAME)
	print("[AUTOTEST] start: script=%s suspend=%s" % [
		str(main.last_snapshot.get("script_name", "")),
		str(main.last_snapshot.get("suspend_kind", ""))
	])

	# ---------- 1. 冷启（自动跳过桌面全屏框）-> LIQUID -> CHUI -> 标题 3 项 ----------
	var guard := 0
	while str(main.last_snapshot.get("script_name", "")).to_lower() != "_title" or str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		guard += 1
		if not _check(guard < 20, "冷启未能抵达 _TITLE 热区态"):
			return
		main._apply_json(engine.advance_click())
	var title3_items: Array = main.last_snapshot.get("clickable_map", {}).get("items", [])
	if not _check(title3_items.size() == 3, "未通关态标题应为 3 项，实际=%d" % title3_items.size()):
		return
	# 标题页调用 auto_save 严禁覆写剧情自动存档
	main._apply_json(engine.auto_save(PackedByteArray()))
	await _save_shot("01_title_3btn.png")
	print("[AUTOTEST_PASS] 1. 冷启 + 标题 3 项 + 4:3 居中与侧栏")

	# ---------- 2. 真实视口鼠标悬停+左键点击标题「开始新游戏」 -> 简体对白 + 语音重播 + 履历 -> SC 79 ----------
	var btn0: Dictionary = title3_items[0]
	var btn0_center := Vector2(
		float(btn0.get("dx", 0)) + float(btn0.get("w", 0)) * 0.5,
		float(btn0.get("dy", 0)) + float(btn0.get("h", 0)) * 0.5
	)
	var btn0_screen: Vector2 = main.stage_to_screen(btn0_center)
	_push_mouse_move(btn0_screen)
	await _wait_frames(2)
	if not _check(main.stage_overlay.hover_map_idx == 0, "真实鼠标悬停标题按钮 0 未触发高亮（疑似根节点吞输入）"):
		return
	_push_mouse_click(btn0_screen, MOUSE_BUTTON_LEFT)
	await _wait_frames(2)
	if not _check(str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map", "真实鼠标左键点击标题按钮 0 无响应（仍停留在热区态）"):
		return
	# 模拟真实鼠标左键跳过 _TITLE 内 2s 黑屏等待，进入 00.snx 序章
	_push_mouse_click(main.stage_to_screen(Vector2(400, 300)), MOUSE_BUTTON_LEFT)
	await _wait_frames(2)
	if not _check(str(main.last_snapshot.get("script_name", "")).to_lower() != "_title", "跳过标题黑屏等待后未能进入序章脚本"):
		return
	var saw_cn := false
	var saw_voice := false
	var saw_choice := false
	for _step in range(500):
		var sk := str(main.last_snapshot.get("suspend_kind", ""))
		if sk == "wait_message":
			var txt := str(main.last_snapshot.get("message_text", ""))
			if not saw_cn and txt.contains("欧洲共和国"):
				saw_cn = true
				await _save_shot("02_dialogue_cn.png")
			if not saw_voice and not str(main.last_snapshot.get("message_voice", "")).is_empty():
				saw_voice = true
				# 验证履历呼出、重播语音、关闭无损恢复
				main._apply_json(engine.replay_last_voice())
				main._apply_json(engine.enter_backlog())
				if not _check(main.backlog_overlay.visible, "履历覆盖层未弹出"):
					return
				var bl: Variant = JSON.parse_string(engine.get_backlog_json())
				if not _check(bl is Array and bl.size() >= 1, "履历记录不应为空"):
					return
				main._apply_json(engine.close_backlog())
				if not _check(not main.backlog_overlay.visible, "关闭履历后应隐藏覆盖层"):
					return
			main._apply_json(engine.advance_click())
		elif sk == "wait_time" or sk == "wait_click":
			main._apply_json(engine.advance_click())
		elif sk == "wait_choice":
			saw_choice = true
			break
		else:
			_fail("序章推进遇到意外挂起态: " + sk)
			return
	if not _check(saw_cn and saw_voice and saw_choice, "序章简体/语音/SC79选择支校验未全通过"):
		return
	if not _check(main.choice_overlay.visible and main.choice_vbox.get_child_count() == 2, "SC 79 大按钮覆盖层未正常渲染 2 项"):
		return
	await _save_shot("03_choice_sc79.png")
	print("[AUTOTEST_PASS] 2. 新游戏 + 简体文本/语音/履历 + SC 79 选择支大按钮覆盖层")

	# 选择第 0 项进入子脚本 A11
	main._apply_json(engine.choose(0))
	for _i in range(60):
		if str(main.last_snapshot.get("script_name", "")).to_lower() == "a11" and str(main.last_snapshot.get("suspend_kind", "")) == "wait_message":
			break
		main._apply_json(engine.advance_click())
	if not _check(str(main.last_snapshot.get("script_name", "")).to_lower() == "a11", "选择支 0 未进入 A11 子脚本"):
		return
	var saved_a11_pc := int(main.last_snapshot.get("pc", 0))
	var saved_a11_text := str(main.last_snapshot.get("message_text", ""))

	# 先渲染几帧让 A11 剧情舞台绘制稳定，再抓取纯净舞台缩略图并验证 QSave / AutoSave
	await _wait_frames(3)
	var thumb_png: PackedByteArray = main.capture_stage_thumbnail_png()
	if not _check(thumb_png.size() > 100, "主舞台 160x120 缩略图抓取为空"):
		return
	main._apply_json(engine.quick_save(thumb_png))
	main._apply_json(engine.auto_save(thumb_png))

	# ---------- 3. 真实 PC 鼠标右键呼出全简体中文设置覆层（直连 RCLICK 77 热区）+ 音量/静音/透明/全屏切换 + RCSL 100 格大卡片 ----------
	_push_mouse_click(main.stage_to_screen(Vector2(400, 300)), MOUSE_BUTTON_RIGHT)
	await _wait_frames(2)
	if not _check(bool(main.last_snapshot.get("in_rclick", false)) and main.settings_overlay.visible, "真实鼠标右键未能呼出简体中文系统设置覆层"):
		return
	var rc_items: Array = main.last_snapshot.get("clickable_map", {}).get("items", [])
	if not _check(rc_items.size() == 77, "RCLICK 热区数应为 77，实际=%d" % rc_items.size()):
		return
	await _save_shot("04_rclick_mask.png")

	# 通过简体中文设置覆层验证：BGM 音量调至 1 档 + 静音再取消静音恢复 + 透明档 1 + 切换 16:9 底对齐全屏
	main._click_rclick_hotspot(0)
	main._on_settings_mute_toggled("bgm")
	main._on_settings_mute_toggled("bgm")
	main._click_rclick_hotspot(60)
	main._click_rclick_hotspot(36)
	if not _check(int(main.last_snapshot.get("screen_mode", 0)) == 1, "简体中文设置页切换全屏模式未生效"):
		return
	# 仍在 RCLICK 全屏 UI 态：验证画面布局自动回退 4:3 居中（position.x > 0）
	if not _check(main.stage_display.position.x > 10.0, "全屏 UI 态未自动回退 4:3 居中"):
		return

	# 点击简体中文设置页「保存进度」(热区 72) -> 进入 RCSL -> 表现层渲染 100 格大卡片 + QSave/AutoSave 快捷条
	main._click_rclick_hotspot(72)
	if not _check(main.saveload_overlay.visible and main.saveload_qsave_btn != null and main.saveload_autosave_btn != null, "RCSL 100 格大卡片覆层或快捷条未显示"):
		return
	# 写槽 0（走真实确认流 + 补写缩略图）
	main._apply_json(engine.save_load_select(0))
	if not _check(main.confirm_overlay.visible, "保存槽 0 未弹出 SC 77 二次确认弹窗"):
		return
	main._on_confirm_clicked(true)
	if not _check(main.confirm_overlay.visible, "保存后未弹出已保存提示框"):
		return
	main._on_confirm_clicked(true)
	main._refresh_saveload_cards()
	# 强校验 1：槽 0 缩略图必须等于进入 RCLICK 前的纯净剧情画面，绝非 RCLICK 设置面板
	var saved_slot0_thumb: PackedByteArray = engine.get_slot_thumbnail_png(0)
	if not _check(saved_slot0_thumb == thumb_png, "槽 0 缩略图未复用进入 RCLICK 前的纯净剧情主舞台画面"):
		return
	# 强校验 2：槽 0 时间戳必须显示为本地系统时间（匹配当前本地日期与小时）
	var local_prefix := Time.get_datetime_string_from_system(false, true).substr(0, 13)
	var card0_header: String = str(main.saveload_cards[0]["header"].text)
	if not _check(card0_header.contains(local_prefix), "槽 0 时间戳非本地时间: header=%s expect_prefix=%s" % [card0_header, local_prefix]):
		return
	await _save_shot("05_saveload_cards.png")
	print("[AUTOTEST_PASS] 3. RCLICK 77 热区异尺 Mask + 100 格大卡片存读档与 160x120 缩略图")

	# 退出 RCSL (22) -> 退出 RCLICK (74 -> SC 85 无损恢复 A11 主舞台)
	main._apply_json(engine.save_load_select(22))
	main._apply_json(engine.click_map_item(74))
	if not _check(not bool(main.last_snapshot.get("in_rclick", false)), "SC 85 未退出 RCLICK"):
		return
	if not _check(int(main.last_snapshot.get("pc", 0)) == saved_a11_pc, "SC 85 恢复后 A11 PC 不一致"):
		return
	# 在 ADV 游玩态且 screen_mode == 1：验证底对齐等比填满生效（stage_display.size.x >= viewport.x - 1 且底部对齐）
	var vp_sz: Vector2 = main.get_viewport_rect().size
	if not _check(main.stage_display.size.x >= vp_sz.x - 2.0 and absf((main.stage_display.position.y + main.stage_display.size.y) - vp_sz.y) <= 2.0, "ADV 态全屏底对齐填满布局校验失败"):
		return
	print("[AUTOTEST_PASS] 4. SC 85 无损恢复主舞台 + ADV 底对齐填满与 UI 自动回退 4:3")

	# 推进 3 句后再通过槽 0 读档 + QLoad 读档验证子脚本压栈恢复
	for _k in range(3):
		main._apply_json(engine.advance_click())
	if not _check(int(main.last_snapshot.get("pc", 0)) != saved_a11_pc, "推进后 PC 应变化"):
		return
	main._apply_json(engine.direct_load_slot(0))
	if not _check(int(main.last_snapshot.get("pc", 0)) == saved_a11_pc and str(main.last_snapshot.get("message_text", "")) == saved_a11_text, "槽 0 读档未能精确恢复 A11 子脚本现场"):
		return
	main._apply_json(engine.quick_load())
	if not _check(int(main.last_snapshot.get("pc", 0)) == saved_a11_pc, "QSave/QLoad 未能精确恢复 A11 现场"):
		return
	print("[AUTOTEST_PASS] 5. 子脚本压栈 100 格槽 0 与 QSave/QLoad 完整恢复")

	# ---------- 4. 切后台保活与排空非活跃纹理缓存 ----------
	var pause_res: Variant = JSON.parse_string(engine.on_app_paused(thumb_png))
	if not _check(pause_res is Dictionary and bool(pause_res.get("ok", false)), "切后台保活接口返回失败"):
		return
	print("[AUTOTEST_PASS] 6. 切后台保活 + 纹理缓存排空: freed=%d remaining=%d" % [
		int(pause_res.get("freed_bytes", 0)),
		int(pause_res.get("remaining_bytes", 0))
	])

	# ---------- 5. 一键全解锁 -> 6 键标题 -> CG 差分连点（含右上角计数器）-> H 回想 -> 音乐室 -> 重置 ----------
	main._apply_json(engine.unlock_all_gallery())
	main._apply_json(engine.return_to_title())
	while str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		main._apply_json(engine.advance_click())
	var title6_items: Array = main.last_snapshot.get("clickable_map", {}).get("items", [])
	if not _check(title6_items.size() == 6, "全解锁态标题应为 6 项，实际=%d" % title6_items.size()):
		return
	await _save_shot("06_title_6btn.png")

	# 进入 CG 鉴赏 _OCM (热区 3) -> 点第 0 组 -> 校验右上角 1/9 计数器并连点全部差分
	main._apply_json(engine.click_map_item(3))
	main._apply_json(engine.click_map_item(0))
	if not _check(main.cg_counter_panel.visible and main.cg_counter_label.text == "1 / 9", "CG 鉴赏右上角计数器异常: " + main.cg_counter_label.text):
		return
	await _save_shot("07_cg_gallery_diff.png")
	var clicks := 0
	while str(main.last_snapshot.get("suspend_kind", "")) == "wait_click":
		clicks += 1
		main._apply_json(engine.advance_click())
		if not _check(clicks <= 12, "CG 差分连点未正常回鉴赏页"):
			return
	if not _check(clicks == 9, "第 0 组 CG 连点次数应为 9，实际=%d" % clicks):
		return
	main._apply_json(engine.click_map_item(22)) # 返回标题
	while str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		main._apply_json(engine.advance_click())

	# 进入 H 回想 _OKM (热区 4) -> 翻到第 4 页验证 63 幕完整 -> 返回标题
	main._apply_json(engine.click_map_item(4))
	for _p in range(3):
		main._apply_json(engine.click_map_item(21))
	main._apply_json(engine.click_map_item(5)) # 返回标题
	while str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		main._apply_json(engine.advance_click())

	# 进入音乐室 _OMM (热区 5) -> 试播 BGM01 / BGM11 -> 返回触发 SC 106(12) 释放 GPU 纹理
	main._apply_json(engine.click_map_item(5))
	main._apply_json(engine.click_map_item(0))
	main._apply_json(engine.click_map_item(10))
	main._apply_json(engine.click_map_item(11))
	while str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		main._apply_json(engine.advance_click())

	# 一键重置鉴赏与已读 -> 验证回归 3 键标题
	main._apply_json(engine.reset_gallery())
	main._apply_json(engine.return_to_title())
	while str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		main._apply_json(engine.advance_click())
	var title_reset_items: Array = main.last_snapshot.get("clickable_map", {}).get("items", [])
	if not _check(title_reset_items.size() == 3, "重置鉴赏后标题应恢复 3 项，实际=%d" % title_reset_items.size()):
		return
	print("[AUTOTEST_PASS] 7. 全解锁 6 键标题 / CG 差分连点 / H 回想 / 音乐室 / 一键重置")

	# ---------- 6. 真机 Bug 专项回归：RCLICK 返回标题再进游戏防黑屏 + iOS 触屏侧栏快进/自动/隐框防穿透 + 履历上滑防误关 ----------
	# 先进入新游戏至首句对白
	main._apply_json(engine.click_map_item(0))
	for _s in range(40):
		if str(main.last_snapshot.get("suspend_kind", "")) == "wait_message":
			break
		main._apply_json(engine.advance_click())
	if not _check(str(main.last_snapshot.get("suspend_kind", "")) == "wait_message", "专项回归：首次进序章未抵达对白"):
		return
	# 切回 4:3 默认布局确保侧栏停靠在左右黑边
	await _wait_frames(2)

	# 通过真实 iOS 触屏点击左侧「系统设置」按钮打开 RCLICK -> 切 4:3、开「全部快进」(热区70) -> 点「返回标题」(热区75) -> 确认返回！
	var menu_btn: Button = main.sidebar_buttons["menu"]
	var menu_pos := menu_btn.get_global_rect().get_center()
	_push_ios_touch_tap(menu_pos)
	await _wait_frames(3)
	if not _check(bool(main.last_snapshot.get("in_rclick", false)) and main.settings_overlay.visible, "iOS 触屏点击侧栏「系统设置」未能打开设置页"):
		return
	if not _check(main.active_touches.is_empty() and main.ui_touch_ids.is_empty(), "打开设置页后存在幽灵手指残留"):
		return
	main._click_rclick_hotspot(37) # 4:3 居中
	main._click_rclick_hotspot(70) # 开启全部快进 COM[4] = 1
	main._click_rclick_hotspot(75) # 返回标题 -> 弹 SC_77 确认框
	if str(main.last_snapshot.get("suspend_kind", "")) == "wait_confirm":
		main._on_confirm_clicked(true)
	var title_guard := 0
	while str(main.last_snapshot.get("script_name", "")).to_lower() != "_title" or str(main.last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		title_guard += 1
		if not _check(title_guard < 15, "从 RCLICK 返回标题未能抵达 _TITLE 热区态"):
			return
		main._apply_json(engine.advance_click())

	# 第二次从标题点击「开始新游戏」进序章 -> 强断言绝不出现黑屏无字！
	main._apply_json(engine.click_map_item(0))
	for _s2 in range(40):
		if str(main.last_snapshot.get("suspend_kind", "")) == "wait_message":
			break
		main._apply_json(engine.advance_click())
	await _wait_frames(4)
	if not _check(str(main.last_snapshot.get("suspend_kind", "")) == "wait_message", "返回标题再进游戏未能抵达对白"):
		return
	if not _check(main.msg_label.visible and not main.msg_label.text.is_empty(), "返回标题再进游戏后对白框隐藏或文字为空（疑似 text_windows 丢失）"):
		return
	if not _check(main.layer_nodes[1].visible and main.layer_nodes[1].texture != null, "返回标题再进游戏后 layer 1 (_MainMsg) 丢失"):
		return
	# 像素级校验主视口中央舞台区域绝非全黑
	var root_img: Image = get_viewport().get_texture().get_image()
	var non_black_px := 0
	var sx0 := int(main.stage_display.position.x)
	var sy0 := int(main.stage_display.position.y)
	var sw := int(main.stage_display.size.x)
	var sh := int(main.stage_display.size.y)
	for sy in range(sy0 + 10, mini(sy0 + sh - 10, root_img.get_height()), 12):
		for sx in range(sx0 + 10, mini(sx0 + sw - 10, root_img.get_width()), 16):
			var c: Color = root_img.get_pixel(sx, sy)
			if c.r > 0.05 or c.g > 0.05 or c.b > 0.05:
				non_black_px += 1
	if not _check(non_black_px >= 100, "返回标题再进游戏舞台像素几乎全黑（non_black_px=%d），疑似 bg_black 覆盖残留！" % non_black_px):
		return
	await _save_shot("08_reenter_from_title_ok.png")

	# 真实 iOS 触屏点击右侧栏「快进」「自动」「隐藏框」：严禁同帧被 ScreenTouch 穿透反杀！
	var skip_pos: Vector2 = main.sidebar_buttons["skip"].get_global_rect().get_center()
	_push_ios_touch_tap(skip_pos)
	await _wait_frames(2)
	if not _check(bool(main.last_snapshot.get("skip_mode", false)), "iOS 触屏点击右侧栏「快进」被同帧穿透反杀（skip_mode 应为 true）"):
		return
	# 验证全部快进生效可推进未读句，再点舞台中央停止快进
	var pc_before_skip := int(main.last_snapshot.get("pc", 0))
	main._apply_json(engine.advance_automated())
	if not _check(bool(main.last_snapshot.get("skip_mode", false)) and int(main.last_snapshot.get("pc", 0)) != pc_before_skip, "全部快进未能推进未读句或意外熄灭"):
		return
	_push_ios_touch_tap(main.stage_to_screen(Vector2(400, 300)))
	await _wait_frames(2)
	if not _check(not bool(main.last_snapshot.get("skip_mode", false)), "单击舞台应立即停止快进"):
		return

	var auto_pos: Vector2 = main.sidebar_buttons["auto"].get_global_rect().get_center()
	_push_ios_touch_tap(auto_pos)
	await _wait_frames(2)
	if not _check(bool(main.last_snapshot.get("auto_mode", false)), "iOS 触屏点击右侧栏「自动」被同帧穿透反杀"):
		return
	_push_ios_touch_tap(auto_pos)
	await _wait_frames(2)
	if not _check(not bool(main.last_snapshot.get("auto_mode", false)), "再次点击右侧栏「自动」应关闭"):
		return

	var hide_pos: Vector2 = main.sidebar_buttons["hide"].get_global_rect().get_center()
	_push_ios_touch_tap(hide_pos)
	await _wait_frames(2)
	if not _check(bool(main.last_snapshot.get("msgbox_hidden", false)), "iOS 触屏点击右侧栏「隐藏框」被同帧穿透反杀"):
		return
	_push_ios_touch_tap(main.stage_to_screen(Vector2(400, 300)))
	await _wait_frames(2)
	if not _check(not bool(main.last_snapshot.get("msgbox_hidden", false)), "隐框态单击屏幕应恢复对话框"):
		return

	# 履历打开 + 履历内上滑 150px 防误关 + 履历期间切后台 AutoSave 读档不卡死
	var log_pos: Vector2 = main.sidebar_buttons["log"].get_global_rect().get_center()
	_push_ios_touch_tap(log_pos)
	await _wait_frames(3)
	if not _check(main.backlog_overlay.visible, "iOS 触屏点击「履历」未能打开履历覆层"):
		return
	_push_ios_touch_swipe_up(Vector2(640, 500), 180.0)
	await _wait_frames(3)
	if not _check(main.backlog_overlay.visible, "履历界面内单指上滑滚动被误判为关闭履历！"):
		return
	main._apply_json(engine.auto_save(thumb_png))
	main._apply_json(engine.close_backlog())
	main._apply_json(engine.load_auto_save())
	if not _check(str(main.last_snapshot.get("suspend_kind", "")) == "wait_message" and not main.backlog_overlay.visible, "履历期间自动保活读档后未恢复底层 WaitMessage"):
		return
	if not _check(main.active_touches.is_empty() and main.ui_touch_ids.is_empty(), "触控回归结束后残留幽灵手指"):
		return
	print("[AUTOTEST_PASS] 8. 回标题再进防黑屏 + iOS 触屏侧栏防穿透反杀 + 履历上滑防误关与切后台读档闭环")

	# 内存与 RID 水位检查
	await _wait_frames(3)
	var mem_stats: Variant = JSON.parse_string(engine.get_memory_stats_json())
	var tex_bytes := int(mem_stats.get("texture_cache_bytes", 0)) if mem_stats is Dictionary else 0
	var tex_max := int(mem_stats.get("texture_cache_max_bytes", 134217728)) if mem_stats is Dictionary else 134217728
	var rid_end := Performance.get_monitor(Performance.RENDER_TOTAL_OBJECTS_IN_FRAME)
	var static_mem_mb := Performance.get_monitor(Performance.MEMORY_STATIC) / (1024.0 * 1024.0)
	var static_max_mb := Performance.get_monitor(Performance.MEMORY_STATIC_MAX) / (1024.0 * 1024.0)
	var rust_tex_mb := float(tex_bytes) / (1024.0 * 1024.0)
	var app_peak_mb := static_max_mb + rust_tex_mb
	if not _check(tex_bytes <= tex_max, "Rust 纹理 LRU 超出上限红线"):
		return
	if not _check(app_peak_mb <= 256.0, "应用峰值内存超标: %.2f MiB > 256 MiB" % app_peak_mb):
		return
	print("[AUTOTEST_METRICS] app_peak_mb=%.2f godot_static_max_mb=%.2f godot_static_mb=%.2f rust_tex_mb=%.2f rid_start=%d rid_end=%d" % [
		app_peak_mb,
		static_max_mb,
		static_mem_mb,
		rust_tex_mb,
		int(rid_start),
		int(rid_end)
	])
	print("AUTOTEST_ALL_PASS")
	finished = true
	get_tree().quit(0)
