extends Control

## 《機動娼艦ヴィクトワール》Godot 4.3 哑终端表现层主控
##
## 架构铁律：
## 1. No Double State：严禁在 GDScript 维护任何剧情/变量/图层业务真相，所有 UI 与舞台状态
##    全部由 Rust `GdLcse10Engine` 返回的增量快照 JSON 单向驱动；
## 2. 固定 14 图层槽位（layer 13 最底 -> layer 0 最顶），零运行时动态 add_child 舞台槽位；
## 3. 锁死 1280x720 根视口，默认 4:3 原比例居中 + 16:9 两侧可折叠半透明侧栏；
##    设置页「全屏」接管为底对齐填满，进入全屏原生 UI 态自动回退 4:3 居中；
## 4. SC 79 文本选择支渲染为 >=44pt 大按钮覆盖层；100 格存读档接管为分页 >=44pt 大卡片；
## 5. 双指手势计数锁存防末指派生点击、单指上滑呼出履历（避开底边安全区）、切后台保活与排空纹理。

const STAGE_W: float = 800.0
const STAGE_H: float = 600.0
const LAYER_COUNT: int = 14
const AUDIO_CHANNEL_COUNT: int = 9
const DEFAULT_PC_IOS_ASSETS_DIR: String = "U:/anti/yz/raw_games/1"
const DEFAULT_PC_RAW_DIR: String = "U:/anti/yz/raw_games/機動娼艦ヴィクトワール"

const StageOverlayScript = preload("res://scripts/stage_overlay.gd")
const TransitionShader = preload("res://shaders/transition.gdshader")

var engine: Object = null
var custom_font: FontFile = null
var last_snapshot: Dictionary = {}
var assets_mounted: bool = false
var asset_root_dir: String = ""
var save_root_dir: String = ""

# 舞台渲染节点（静态预建，运行时零动态增删槽位）
var stage_viewport: SubViewport = null
var stage_root: Control = null
var layer_nodes: Array[TextureRect] = []
var layer_textures: Array[Texture2D] = []
var stage_overlay: Control = null
var msg_label: RichTextLabel = null
var transition_rect: TextureRect = null
var transition_mat: ShaderMaterial = null
var transition_prev_tex: ImageTexture = null
var cached_gameplay_thumb_png: PackedByteArray = PackedByteArray()
var rule_mask_cache: Dictionary = {}

# 主视口显示与侧栏
var stage_display: TextureRect = null
var left_sidebar: PanelContainer = null
var right_sidebar: PanelContainer = null
var sidebar_toggle_btn: Button = null
var sidebar_collapsed: bool = false
var sidebar_buttons: Dictionary = {}
var cg_counter_panel: PanelContainer = null
var cg_counter_label: Label = null
var toast_label: Label = null
var toast_timer: float = 0.0

# 移动端覆盖层（全部静态预建）
var settings_overlay: Control = null
var settings_bars: Dictionary = {}
var settings_toggles: Dictionary = {}
var settings_actions: Dictionary = {}

var choice_overlay: Control = null
var choice_vbox: VBoxContainer = null
var choice_locked: bool = false

var saveload_overlay: Control = null
var saveload_title: Label = null
var saveload_page_tabs: Array[Button] = []
var saveload_qsave_btn: Button = null
var saveload_autosave_btn: Button = null
var saveload_grid: GridContainer = null
var saveload_cards: Array[Dictionary] = []
var saveload_current_page: int = 0
var saveload_is_save: bool = false
var saveload_direct_mode: bool = false

var confirm_overlay: Control = null
var confirm_title_label: Label = null
var confirm_msg_label: Label = null
var confirm_ok_btn: Button = null
var confirm_cancel_btn: Button = null
var local_confirm_action: Callable = Callable()

var backlog_overlay: Control = null
var backlog_scroll: ScrollContainer = null
var backlog_vbox: VBoxContainer = null

var missing_overlay: Control = null
var missing_list_label: Label = null

# 音频 9 声道固定池（4 Bus: BGM / SE / BGV(含Panner) / Voice）
var audio_players: Array[AudioStreamPlayer] = []
var audio_channel_volumes: Array[int] = [42, 100, 100, 100, 100, 100, 100, 100, 100]
var audio_paused_positions: Array[float] = []
var bg_paused_channels: Array[bool] = []
var audio_loop_tracks: Array[Dictionary] = []
var bgv_panner: AudioEffectPanner = null

# 定时器与演出状态
var wait_timer: float = 0.0
var auto_timer: float = 0.0
var skip_timer: float = 0.0
var transition_active: bool = false
var transition_elapsed: float = 0.0
var transition_duration: float = 0.25
var typewriter_elapsed: float = 0.0
var typewriter_total_chars: int = 0
var last_rendered_msg_key: String = ""

# 触控手势状态机（多指计数锁存防末指派生点击 + HUD 按钮防穿透）
var active_touches: Dictionary = {}
var ui_touch_ids: Dictionary = {}
var multi_touch_latched: bool = false
var swipe_start_pos: Vector2 = Vector2.ZERO
var swipe_active: bool = false
var swipe_consumed: bool = false

# 自动化回归测试模式标记
var autotest_mode: bool = false


func _ready() -> void:
	# 移动端强制锁定传感器横屏（支持左右 180° 自动旋转，彻底禁用竖屏）
	if OS.has_feature("ios") or OS.has_feature("android"):
		DisplayServer.screen_set_orientation(DisplayServer.SCREEN_SENSOR_LANDSCAPE)
	# 根 Control 必须设为 MOUSE_FILTER_IGNORE，否则会吞掉全部鼠标/触控事件导致 _unhandled_input 失效
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	set_anchors_preset(Control.PRESET_FULL_RECT)
	color_background()
	_init_audio_pool()
	_build_stage_viewport()
	_build_sidebars()
	_build_cg_counter()
	_build_settings_overlay()
	_build_choice_overlay()
	_build_saveload_overlay()
	_build_backlog_overlay()
	_build_confirm_overlay()
	_build_missing_assets_overlay()
	_build_toast()

	get_viewport().size_changed.connect(_layout_viewport)
	_layout_viewport()

	# 先检测自动化测试标记，确保任何启动异常都能立即 quit(1) 不挂起
	for arg in OS.get_cmdline_user_args():
		if arg == "--victoire-autotest":
			autotest_mode = true
	for arg in OS.get_cmdline_args():
		if arg == "--victoire-autotest":
			autotest_mode = true

	# 检测 GDExtension 节点类
	if not ClassDB.class_exists(&"GdLcse10Engine"):
		push_error("[Victoire] GdLcse10Engine GDExtension 未加载，请检查原生核心库 (lcse10_godot)")
		_show_missing_overlay(["GDExtension 原生核心库 (lcse10_godot)"])
		if autotest_mode:
			get_tree().quit(1)
		return

	engine = ClassDB.instantiate(&"GdLcse10Engine")
	add_child(engine)

	asset_root_dir = _resolve_asset_dir()
	save_root_dir = _resolve_save_dir()

	_try_mount_assets()

	if autotest_mode:
		var runner_script: Script = load("res://scripts/autotest_runner.gd")
		if runner_script != null and runner_script.can_instantiate():
			var runner: Node = runner_script.new()
			runner.name = "AutotestRunner"
			add_child(runner)
		else:
			push_error("[Victoire] 无法加载 res://scripts/autotest_runner.gd")
			get_tree().quit(1)


func color_background() -> void:
	var bg := ColorRect.new()
	bg.name = "RootBlackBg"
	bg.color = Color(0.02, 0.02, 0.03, 1.0)
	bg.set_anchors_preset(Control.PRESET_FULL_RECT)
	bg.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(bg)


func _init_audio_pool() -> void:
	audio_players.clear()
	audio_paused_positions.clear()
	bg_paused_channels.clear()
	audio_loop_tracks.clear()
	var bgv_bus_idx := AudioServer.get_bus_index(&"BGV")
	if bgv_bus_idx >= 0 and AudioServer.get_bus_effect_count(bgv_bus_idx) > 0:
		var fx := AudioServer.get_bus_effect(bgv_bus_idx, 0)
		if fx is AudioEffectPanner:
			bgv_panner = fx as AudioEffectPanner

	for ch in range(AUDIO_CHANNEL_COUNT):
		var p := AudioStreamPlayer.new()
		p.name = "AudioCh%d" % ch
		if ch == 0:
			p.bus = &"BGM"
		elif ch == 3:
			p.bus = &"Voice"
		elif ch == 5 or ch == 6 or ch == 7:
			p.bus = &"BGV"
		else:
			p.bus = &"SE"
		add_child(p)
		audio_players.append(p)
		audio_paused_positions.append(0.0)
		bg_paused_channels.append(false)
		audio_loop_tracks.append({})


func _build_stage_viewport() -> void:
	stage_viewport = SubViewport.new()
	stage_viewport.name = "StageSubViewport"
	stage_viewport.size = Vector2i(int(STAGE_W), int(STAGE_H))
	stage_viewport.transparent_bg = false
	stage_viewport.render_target_update_mode = SubViewport.UPDATE_ALWAYS
	add_child(stage_viewport)

	stage_root = Control.new()
	stage_root.name = "StageRoot800x600"
	stage_root.size = Vector2(STAGE_W, STAGE_H)
	stage_root.clip_contents = true
	stage_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_viewport.add_child(stage_root)

	var stage_bg := ColorRect.new()
	stage_bg.color = Color.BLACK
	stage_bg.size = Vector2(STAGE_W, STAGE_H)
	stage_bg.mouse_filter = Control.MOUSE_FILTER_IGNORE
	stage_root.add_child(stage_bg)

	# 静态预建 14 个固定图层槽位：LCSE Z-Order 为 layer 13 最底 -> layer 0 最顶
	layer_nodes.resize(LAYER_COUNT)
	layer_textures.resize(LAYER_COUNT)
	for rev in range(LAYER_COUNT):
		var idx := LAYER_COUNT - 1 - rev
		var tr := TextureRect.new()
		tr.name = "LayerSlot_%02d" % idx
		tr.visible = false
		tr.mouse_filter = Control.MOUSE_FILTER_IGNORE
		tr.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
		tr.stretch_mode = TextureRect.STRETCH_KEEP
		stage_root.add_child(tr)
		layer_nodes[idx] = tr
		layer_textures[idx] = null

	# 主消息窗文本渲染（严格落在 _MainMsg 顶边白线 y=435 下方安全区，5 行长台词零裁切且绝不擦碰白边）
	msg_label = RichTextLabel.new()
	msg_label.name = "MainDialogueLabel"
	msg_label.position = Vector2(54, 440)
	msg_label.size = Vector2(688, 152)
	msg_label.bbcode_enabled = false
	msg_label.scroll_active = false
	msg_label.fit_content = false
	msg_label.mouse_filter = Control.MOUSE_FILTER_IGNORE
	msg_label.add_theme_color_override(&"default_color", Color.WHITE)
	msg_label.add_theme_color_override(&"font_shadow_color", Color(0, 0, 0, 0.9))
	msg_label.add_theme_constant_override(&"shadow_offset_x", 2)
	msg_label.add_theme_constant_override(&"shadow_offset_y", 2)
	msg_label.add_theme_constant_override(&"line_separation", 4)
	msg_label.add_theme_font_size_override(&"normal_font_size", 24)
	stage_root.add_child(msg_label)

	# 零动态节点直绘层（ClickableMap 77 热区与 5 枚原生 HUD 按钮）
	stage_overlay = StageOverlayScript.new()
	stage_overlay.name = "StageOverlay"
	stage_overlay.size = Vector2(STAGE_W, STAGE_H)
	stage_root.add_child(stage_overlay)

	# 顶层转场覆层（兼容 Crossfade 与 5 张规则图渐变 Shader）
	transition_rect = TextureRect.new()
	transition_rect.name = "TransitionOverlay"
	transition_rect.size = Vector2(STAGE_W, STAGE_H)
	transition_rect.visible = false
	transition_rect.mouse_filter = Control.MOUSE_FILTER_IGNORE
	transition_rect.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
	transition_mat = ShaderMaterial.new()
	transition_mat.shader = TransitionShader
	transition_mat.set_shader_parameter(&"mode", 0)
	transition_mat.set_shader_parameter(&"progress", 1.0)
	transition_rect.material = transition_mat
	stage_root.add_child(transition_rect)

	# 主视口呈现节点
	stage_display = TextureRect.new()
	stage_display.name = "StageDisplay"
	stage_display.texture = stage_viewport.get_texture()
	stage_display.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
	stage_display.stretch_mode = TextureRect.STRETCH_SCALE
	stage_display.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(stage_display)


func _build_sidebars() -> void:
	# 16:9 两侧可一键折叠隐藏的半透明触控快捷栏（拦截点击严禁穿透舞台）
	left_sidebar = _make_sidebar_panel("LeftSidebar")
	add_child(left_sidebar)
	var lv := VBoxContainer.new()
	lv.add_theme_constant_override(&"separation", 8)
	left_sidebar.add_child(lv)

	_add_sidebar_btn(lv, "menu", "系统设置", func(): _on_sidebar_menu())
	_add_sidebar_btn(lv, "save", "存  档", func(): _open_direct_saveload(true))
	_add_sidebar_btn(lv, "load", "读  档", func(): _open_direct_saveload(false))
	_add_sidebar_btn(lv, "qsave", "快  存", func(): _on_quick_save())
	_add_sidebar_btn(lv, "qload", "快  读", func(): _on_quick_load())
	_add_sidebar_btn(lv, "unlock", "全解锁", func(): _on_unlock_gallery_prompt())

	right_sidebar = _make_sidebar_panel("RightSidebar")
	add_child(right_sidebar)
	var rv := VBoxContainer.new()
	rv.add_theme_constant_override(&"separation", 8)
	right_sidebar.add_child(rv)

	_add_sidebar_btn(rv, "auto", "自  动", func(): _apply_json(engine.toggle_auto_mode()))
	_add_sidebar_btn(rv, "skip", "快  进", func(): _apply_json(engine.toggle_skip_mode()))
	_add_sidebar_btn(rv, "log", "履  历", func(): _on_open_backlog())
	_add_sidebar_btn(rv, "voice", "重播语音", func(): _apply_json(engine.replay_last_voice()))
	_add_sidebar_btn(rv, "hide", "隐藏框", func(): _apply_json(engine.toggle_hide_msgbox()))
	_add_sidebar_btn(rv, "reset", "重置鉴赏", func(): _on_reset_gallery_prompt())

	# 顶部右上角小巧折叠/展开手柄（始终可单手切换侧栏显隐）
	sidebar_toggle_btn = Button.new()
	sidebar_toggle_btn.name = "SidebarToggleBtn"
	sidebar_toggle_btn.text = "收起侧栏"
	sidebar_toggle_btn.custom_minimum_size = Vector2(96, 40)
	sidebar_toggle_btn.focus_mode = Control.FOCUS_NONE
	_style_button(sidebar_toggle_btn, Color(0.10, 0.14, 0.22, 0.78))
	sidebar_toggle_btn.pressed.connect(_toggle_sidebars)
	add_child(sidebar_toggle_btn)


func _make_sidebar_panel(p_name: String) -> PanelContainer:
	var panel := PanelContainer.new()
	panel.name = p_name
	panel.mouse_filter = Control.MOUSE_FILTER_STOP
	var sb := StyleBoxFlat.new()
	sb.bg_color = Color(0.05, 0.08, 0.13, 0.76)
	sb.border_color = Color(0.32, 0.45, 0.65, 0.45)
	sb.set_border_width_all(1)
	sb.set_corner_radius_all(10)
	sb.set_content_margin_all(8)
	panel.add_theme_stylebox_override(&"panel", sb)
	return panel


func _add_sidebar_btn(parent: VBoxContainer, key: String, text: String, cb: Callable) -> void:
	var btn := Button.new()
	btn.name = "SideBtn_%s" % key
	btn.text = text
	btn.custom_minimum_size = Vector2(124, 56)
	btn.focus_mode = Control.FOCUS_NONE
	_style_button(btn, Color(0.14, 0.20, 0.30, 0.88))
	btn.pressed.connect(cb)
	parent.add_child(btn)
	sidebar_buttons[key] = btn


func _build_cg_counter() -> void:
	cg_counter_panel = PanelContainer.new()
	cg_counter_panel.name = "CgCounterPanel"
	cg_counter_panel.visible = false
	cg_counter_panel.mouse_filter = Control.MOUSE_FILTER_IGNORE
	var sb := StyleBoxFlat.new()
	sb.bg_color = Color(0.03, 0.05, 0.09, 0.72)
	sb.set_corner_radius_all(8)
	sb.set_content_margin_all(8)
	cg_counter_panel.add_theme_stylebox_override(&"panel", sb)
	cg_counter_label = Label.new()
	cg_counter_label.add_theme_font_size_override(&"font_size", 22)
	cg_counter_label.add_theme_color_override(&"font_color", Color(0.95, 0.96, 1.0))
	cg_counter_panel.add_child(cg_counter_label)
	add_child(cg_counter_panel)


func _build_settings_overlay() -> void:
	# RCLICK 77 热区全简体中文系统设置覆层（1:1 直连 Rust RCLICK.SNX 热区索引 0..76，零双份状态）
	settings_overlay = Control.new()
	settings_overlay.name = "SettingsOverlay"
	settings_overlay.visible = false
	settings_overlay.set_anchors_preset(Control.PRESET_FULL_RECT)
	settings_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	add_child(settings_overlay)

	var bg := ColorRect.new()
	bg.color = Color(0.03, 0.05, 0.09, 0.94)
	bg.set_anchors_preset(Control.PRESET_FULL_RECT)
	bg.mouse_filter = Control.MOUSE_FILTER_STOP
	settings_overlay.add_child(bg)

	var margin := MarginContainer.new()
	margin.set_anchors_preset(Control.PRESET_FULL_RECT)
	margin.add_theme_constant_override(&"margin_left", 36)
	margin.add_theme_constant_override(&"margin_right", 36)
	margin.add_theme_constant_override(&"margin_top", 20)
	margin.add_theme_constant_override(&"margin_bottom", 20)
	settings_overlay.add_child(margin)

	var root_v := VBoxContainer.new()
	root_v.add_theme_constant_override(&"separation", 14)
	margin.add_child(root_v)

	# 顶栏
	var top_h := HBoxContainer.new()
	top_h.add_theme_constant_override(&"separation", 12)
	root_v.add_child(top_h)

	var title := Label.new()
	title.text = "系统设置"
	title.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	title.add_theme_font_size_override(&"font_size", 28)
	title.add_theme_color_override(&"font_color", Color(0.94, 0.97, 1.0))
	top_h.add_child(title)

	var top_close := Button.new()
	top_close.name = "SettingsTopCloseBtn"
	top_close.text = "返回游戏"
	top_close.custom_minimum_size = Vector2(132, 46)
	top_close.focus_mode = Control.FOCUS_NONE
	_style_button(top_close, Color(0.45, 0.16, 0.18, 0.95))
	top_close.pressed.connect(func(): _click_rclick_hotspot(74))
	top_h.add_child(top_close)

	# 中部左右两栏
	var body_h := HBoxContainer.new()
	body_h.size_flags_vertical = Control.SIZE_EXPAND_FILL
	body_h.add_theme_constant_override(&"separation", 20)
	root_v.add_child(body_h)

	var left_card := _make_settings_card("声音设置")
	body_h.add_child(left_card["panel"])
	var left_v: VBoxContainer = left_card["vbox"]
	_add_settings_level_row(left_v, "bgm", "背景音乐 (BGM)", 0, 10, 11)
	_add_settings_level_row(left_v, "se", "音效与环境音 (SE/BGV)", 12, 22, 23)
	_add_settings_level_row(left_v, "voice", "角色语音 (Voice)", 24, 34, 35)

	var right_card := _make_settings_card("阅读与画面设置")
	body_h.add_child(right_card["panel"])
	var right_v: VBoxContainer = right_card["vbox"]
	_add_settings_level_row(right_v, "msg_spd", "文字显示速度", 40, -1, -1)
	_add_settings_level_row(right_v, "auto_spd", "自动播放速度", 50, -1, -1)
	_add_settings_level_row(right_v, "alpha", "对话框透明度", 60, -1, -1)
	_add_settings_pair_row(right_v, "skip_scope", "快进范围", "仅已读", 71, "全部快进", 70)
	_add_settings_pair_row(right_v, "screen_mode", "画面模式", "4:3 居中", 37, "16:9 底对齐填满", 36)
	_add_settings_pair_row(right_v, "effects", "演出特效", "开  启", 38, "关  闭", 39)

	# 底部 5 个系统操作按钮（完整 1:1 映射 RCLICK 热区 72..76）
	var bot_h := HBoxContainer.new()
	bot_h.add_theme_constant_override(&"separation", 14)
	root_v.add_child(bot_h)

	var action_defs := [
		["save", "保存进度", 72, Color(0.16, 0.34, 0.56, 0.96)],
		["load", "读取进度", 73, Color(0.16, 0.34, 0.56, 0.96)],
		["resume", "返回游戏", 74, Color(0.16, 0.44, 0.36, 0.96)],
		["title", "返回标题", 75, Color(0.36, 0.25, 0.16, 0.96)],
		["exit", "结束游戏", 76, Color(0.45, 0.16, 0.18, 0.96)],
	]
	for adef in action_defs:
		var btn := Button.new()
		btn.name = "SettingsAction_%s" % str(adef[0])
		btn.text = str(adef[1])
		btn.custom_minimum_size = Vector2(0, 52)
		btn.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		btn.focus_mode = Control.FOCUS_NONE
		_style_button(btn, adef[3])
		var hs_idx: int = int(adef[2])
		btn.pressed.connect(func(): _click_rclick_hotspot(hs_idx))
		bot_h.add_child(btn)
		settings_actions[str(adef[0])] = {"btn": btn, "hotspot": hs_idx}


func _make_settings_card(card_title: String) -> Dictionary:
	var panel := PanelContainer.new()
	panel.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	panel.size_flags_vertical = Control.SIZE_EXPAND_FILL
	var sb := StyleBoxFlat.new()
	sb.bg_color = Color(0.07, 0.10, 0.16, 0.92)
	sb.border_color = Color(0.32, 0.45, 0.65, 0.55)
	sb.set_border_width_all(1)
	sb.set_corner_radius_all(12)
	sb.set_content_margin_all(16)
	panel.add_theme_stylebox_override(&"panel", sb)

	var v := VBoxContainer.new()
	v.add_theme_constant_override(&"separation", 12)
	panel.add_child(v)

	var h := Label.new()
	h.text = card_title
	h.add_theme_font_size_override(&"font_size", 22)
	h.add_theme_color_override(&"font_color", Color(0.76, 0.88, 1.0))
	v.add_child(h)
	return {"panel": panel, "vbox": v}


func _add_settings_level_row(parent: VBoxContainer, key: String, label_text: String, base_idx: int, on_idx: int, off_idx: int) -> void:
	var box := VBoxContainer.new()
	box.add_theme_constant_override(&"separation", 6)
	parent.add_child(box)

	var top := HBoxContainer.new()
	top.add_theme_constant_override(&"separation", 10)
	box.add_child(top)

	var lbl := Label.new()
	lbl.text = label_text
	lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	lbl.add_theme_font_size_override(&"font_size", 19)
	top.add_child(lbl)

	var val_lbl := Label.new()
	val_lbl.text = "—"
	val_lbl.add_theme_font_size_override(&"font_size", 18)
	val_lbl.add_theme_color_override(&"font_color", Color(0.85, 0.93, 1.0))
	top.add_child(val_lbl)

	var mute_btn: Button = null
	if on_idx >= 0 and off_idx >= 0:
		mute_btn = Button.new()
		mute_btn.name = "SettingsMute_%s" % key
		mute_btn.text = "静音"
		mute_btn.custom_minimum_size = Vector2(82, 36)
		mute_btn.focus_mode = Control.FOCUS_NONE
		_style_button(mute_btn, Color(0.18, 0.25, 0.36, 0.95))
		mute_btn.add_theme_font_size_override(&"font_size", 16)
		var captured_key := key
		mute_btn.pressed.connect(func(): _on_settings_mute_toggled(captured_key))
		top.add_child(mute_btn)

	var seg_h := HBoxContainer.new()
	seg_h.add_theme_constant_override(&"separation", 5)
	box.add_child(seg_h)

	var seg_btns: Array[Button] = []
	for step in range(10):
		var sb := Button.new()
		sb.name = "SettingsSeg_%s_%d" % [key, step]
		sb.text = str(step + 1)
		sb.custom_minimum_size = Vector2(0, 42)
		sb.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		sb.focus_mode = Control.FOCUS_NONE
		_style_button(sb, Color(0.12, 0.17, 0.26, 0.95))
		sb.add_theme_font_size_override(&"font_size", 16)
		var target_hs := base_idx + step
		sb.pressed.connect(func(): _click_rclick_hotspot(target_hs))
		seg_h.add_child(sb)
		seg_btns.append(sb)

	settings_bars[key] = {
		"base_idx": base_idx,
		"on_idx": on_idx,
		"off_idx": off_idx,
		"val_lbl": val_lbl,
		"mute_btn": mute_btn,
		"seg_btns": seg_btns,
	}


func _add_settings_pair_row(parent: VBoxContainer, key: String, label_text: String, left_text: String, left_hs: int, right_text: String, right_hs: int) -> void:
	var h := HBoxContainer.new()
	h.add_theme_constant_override(&"separation", 10)
	parent.add_child(h)

	var lbl := Label.new()
	lbl.text = label_text
	lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	lbl.add_theme_font_size_override(&"font_size", 19)
	h.add_child(lbl)

	var btn_l := Button.new()
	btn_l.name = "SettingsToggle_%s_L" % key
	btn_l.text = left_text
	btn_l.custom_minimum_size = Vector2(150, 44)
	btn_l.focus_mode = Control.FOCUS_NONE
	_style_button(btn_l, Color(0.13, 0.19, 0.29, 0.95))
	btn_l.add_theme_font_size_override(&"font_size", 17)
	btn_l.pressed.connect(func(): _click_rclick_hotspot(left_hs))
	h.add_child(btn_l)

	var btn_r := Button.new()
	btn_r.name = "SettingsToggle_%s_R" % key
	btn_r.text = right_text
	btn_r.custom_minimum_size = Vector2(168, 44)
	btn_r.focus_mode = Control.FOCUS_NONE
	_style_button(btn_r, Color(0.13, 0.19, 0.29, 0.95))
	btn_r.add_theme_font_size_override(&"font_size", 17)
	btn_r.pressed.connect(func(): _click_rclick_hotspot(right_hs))
	h.add_child(btn_r)

	settings_toggles[key] = {
		"left_btn": btn_l,
		"left_hs": left_hs,
		"right_btn": btn_r,
		"right_hs": right_hs,
	}


func _click_rclick_hotspot(hotspot_idx: int) -> void:
	if not bool(last_snapshot.get("in_rclick", false)):
		return
	if str(last_snapshot.get("suspend_kind", "")) != "wait_clickable_map":
		return
	var items: Array = last_snapshot.get("clickable_map", {}).get("items", [])
	if hotspot_idx < 0 or hotspot_idx >= items.size():
		return
	if not bool(items[hotspot_idx].get("enabled", false)):
		return
	_apply_json(engine.click_map_item(hotspot_idx))


func _on_settings_mute_toggled(key: String) -> void:
	if not settings_bars.has(key):
		return
	var bar: Dictionary = settings_bars[key]
	var on_idx: int = int(bar["on_idx"])
	var off_idx: int = int(bar["off_idx"])
	var items: Array = last_snapshot.get("clickable_map", {}).get("items", [])
	if on_idx >= 0 and on_idx < items.size() and bool(items[on_idx].get("enabled", false)):
		_click_rclick_hotspot(on_idx)
	elif off_idx >= 0 and off_idx < items.size() and bool(items[off_idx].get("enabled", false)):
		_click_rclick_hotspot(off_idx)


func _refresh_settings_overlay(snap: Dictionary) -> void:
	var cmap: Variant = snap.get("clickable_map", null)
	if not (cmap is Dictionary):
		return
	var items: Array = cmap.get("items", [])
	if items.size() < 77:
		return

	var active_col := Color(0.20, 0.50, 0.84, 0.98)
	var inactive_col := Color(0.11, 0.16, 0.24, 0.94)
	var muted_col := Color(0.48, 0.18, 0.20, 0.96)
	var unmuted_col := Color(0.15, 0.36, 0.28, 0.95)

	for key in settings_bars.keys():
		var bar: Dictionary = settings_bars[key]
		var base_idx: int = int(bar["base_idx"])
		var on_idx: int = int(bar["on_idx"])
		var off_idx: int = int(bar["off_idx"])
		var seg_btns: Array = bar["seg_btns"]
		var val_lbl: Label = bar["val_lbl"]
		var mute_btn: Button = bar["mute_btn"]

		var level := 0
		for step in range(10):
			var it: Dictionary = items[base_idx + step]
			var filled := int(it.get("sy", 460)) == 450
			if filled:
				level = step + 1
			var sb: Button = seg_btns[step]
			_style_button(sb, active_col if filled else inactive_col)
			sb.add_theme_font_size_override(&"font_size", 16)

		var is_muted := false
		if on_idx >= 0 and on_idx < items.size():
			is_muted = bool(items[on_idx].get("enabled", false))
		if mute_btn != null:
			mute_btn.text = "已静音" if is_muted else "开启中"
			_style_button(mute_btn, muted_col if is_muted else unmuted_col)
			mute_btn.add_theme_font_size_override(&"font_size", 16)

		if is_muted:
			val_lbl.text = "静音 (0)"
		elif key == "msg_spd" and level == 10:
			val_lbl.text = "10 / 10（瞬间显字）"
		else:
			val_lbl.text = "%d / 10" % level

	for key in settings_toggles.keys():
		var tg: Dictionary = settings_toggles[key]
		var btn_l: Button = tg["left_btn"]
		var btn_r: Button = tg["right_btn"]
		var lhs: int = int(tg["left_hs"])
		var rhs: int = int(tg["right_hs"])
		# RCLICK 中“当前已选中”的按钮 enabled=false，“可切换的另一侧” enabled=true
		var l_active := not bool(items[lhs].get("enabled", true))
		var r_active := not bool(items[rhs].get("enabled", true))
		_style_button(btn_l, active_col if l_active else inactive_col)
		_style_button(btn_r, active_col if r_active else inactive_col)
		btn_l.add_theme_font_size_override(&"font_size", 17)
		btn_r.add_theme_font_size_override(&"font_size", 17)

	for akey in settings_actions.keys():
		var ad: Dictionary = settings_actions[akey]
		var btn: Button = ad["btn"]
		var hs: int = int(ad["hotspot"])
		btn.disabled = not bool(items[hs].get("enabled", false))


func _build_choice_overlay() -> void:
	# SC 79 文本选择支：自适应 >=44pt 大按钮覆盖层（命中即锁死防双击穿透）
	choice_overlay = Control.new()
	choice_overlay.name = "ChoiceOverlay"
	choice_overlay.visible = false
	choice_overlay.set_anchors_preset(Control.PRESET_FULL_RECT)
	choice_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	add_child(choice_overlay)

	var dim := ColorRect.new()
	dim.color = Color(0, 0, 0, 0.48)
	dim.set_anchors_preset(Control.PRESET_FULL_RECT)
	dim.mouse_filter = Control.MOUSE_FILTER_STOP
	choice_overlay.add_child(dim)

	var center := CenterContainer.new()
	center.set_anchors_preset(Control.PRESET_FULL_RECT)
	choice_overlay.add_child(center)

	choice_vbox = VBoxContainer.new()
	choice_vbox.add_theme_constant_override(&"separation", 20)
	choice_vbox.custom_minimum_size = Vector2(720, 0)
	center.add_child(choice_vbox)


func _build_saveload_overlay() -> void:
	# 100 格常规存读档：5 页 × 20 格 >=44pt 分页大卡片覆层 + QSave/AutoSave 快捷条
	saveload_overlay = Control.new()
	saveload_overlay.name = "SaveLoadOverlay"
	saveload_overlay.visible = false
	saveload_overlay.set_anchors_preset(Control.PRESET_FULL_RECT)
	saveload_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	add_child(saveload_overlay)

	var bg := ColorRect.new()
	bg.color = Color(0.03, 0.05, 0.09, 0.94)
	bg.set_anchors_preset(Control.PRESET_FULL_RECT)
	bg.mouse_filter = Control.MOUSE_FILTER_STOP
	saveload_overlay.add_child(bg)

	var margin := MarginContainer.new()
	margin.set_anchors_preset(Control.PRESET_FULL_RECT)
	margin.add_theme_constant_override(&"margin_left", 32)
	margin.add_theme_constant_override(&"margin_right", 32)
	margin.add_theme_constant_override(&"margin_top", 20)
	margin.add_theme_constant_override(&"margin_bottom", 20)
	saveload_overlay.add_child(margin)

	var root_v := VBoxContainer.new()
	root_v.add_theme_constant_override(&"separation", 12)
	margin.add_child(root_v)

	# 顶栏：标题 + 5 个分页标签 + 关闭按钮
	var top_h := HBoxContainer.new()
	top_h.add_theme_constant_override(&"separation", 10)
	root_v.add_child(top_h)

	saveload_title = Label.new()
	saveload_title.text = "保存进度 (100格)"
	saveload_title.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	saveload_title.add_theme_font_size_override(&"font_size", 22)
	top_h.add_child(saveload_title)

	saveload_page_tabs.clear()
	for p in range(5):
		var tab := Button.new()
		tab.name = "PageTab_%d" % p
		tab.text = "P%d (%02d-%02d)" % [p + 1, p * 20, p * 20 + 19]
		tab.custom_minimum_size = Vector2(124, 48)
		tab.focus_mode = Control.FOCUS_NONE
		_style_button(tab, Color(0.14, 0.22, 0.35, 0.95))
		var page_idx := p
		tab.pressed.connect(func(): _on_saveload_page_clicked(page_idx))
		top_h.add_child(tab)
		saveload_page_tabs.append(tab)

	var close_btn := Button.new()
	close_btn.name = "SaveLoadCloseBtn"
	close_btn.text = "返 回"
	close_btn.custom_minimum_size = Vector2(104, 48)
	close_btn.focus_mode = Control.FOCUS_NONE
	_style_button(close_btn, Color(0.45, 0.16, 0.18, 0.95))
	close_btn.pressed.connect(_on_saveload_close)
	top_h.add_child(close_btn)

	# 特殊快捷槽位条（独立快存 QSave + 自动保活 AutoSave，物理隔离于 100 格常规槽）
	var special_h := HBoxContainer.new()
	special_h.add_theme_constant_override(&"separation", 14)
	root_v.add_child(special_h)

	saveload_qsave_btn = Button.new()
	saveload_qsave_btn.name = "SpecialQSaveBtn"
	saveload_qsave_btn.custom_minimum_size = Vector2(0, 46)
	saveload_qsave_btn.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	saveload_qsave_btn.clip_text = true
	saveload_qsave_btn.text_overrun_behavior = TextServer.OVERRUN_TRIM_ELLIPSIS
	saveload_qsave_btn.focus_mode = Control.FOCUS_NONE
	_style_button(saveload_qsave_btn, Color(0.14, 0.25, 0.36, 0.95))
	saveload_qsave_btn.add_theme_font_size_override(&"font_size", 17)
	saveload_qsave_btn.pressed.connect(_on_special_qsave_clicked)
	special_h.add_child(saveload_qsave_btn)

	saveload_autosave_btn = Button.new()
	saveload_autosave_btn.name = "SpecialAutoSaveBtn"
	saveload_autosave_btn.custom_minimum_size = Vector2(0, 46)
	saveload_autosave_btn.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	saveload_autosave_btn.clip_text = true
	saveload_autosave_btn.text_overrun_behavior = TextServer.OVERRUN_TRIM_ELLIPSIS
	saveload_autosave_btn.focus_mode = Control.FOCUS_NONE
	_style_button(saveload_autosave_btn, Color(0.16, 0.22, 0.34, 0.95))
	saveload_autosave_btn.add_theme_font_size_override(&"font_size", 17)
	saveload_autosave_btn.pressed.connect(_on_special_autosave_clicked)
	special_h.add_child(saveload_autosave_btn)

	# 滚动大卡片区（静态预建 20 张 >=84px 高的大卡片，切页复用 0 泄漏）
	var scroll := ScrollContainer.new()
	scroll.size_flags_vertical = Control.SIZE_EXPAND_FILL
	scroll.horizontal_scroll_mode = ScrollContainer.SCROLL_MODE_DISABLED
	root_v.add_child(scroll)

	saveload_grid = GridContainer.new()
	saveload_grid.columns = 2
	saveload_grid.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	saveload_grid.add_theme_constant_override(&"h_separation", 14)
	saveload_grid.add_theme_constant_override(&"v_separation", 12)
	scroll.add_child(saveload_grid)

	saveload_cards.clear()
	for row in range(20):
		var card_btn := Button.new()
		card_btn.name = "SaveCard_%02d" % row
		card_btn.custom_minimum_size = Vector2(0, 102)
		card_btn.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		card_btn.focus_mode = Control.FOCUS_NONE
		_style_button(card_btn, Color(0.10, 0.14, 0.22, 0.95))
		var row_idx := row
		card_btn.pressed.connect(func(): _on_saveload_card_clicked(row_idx))
		saveload_grid.add_child(card_btn)

		var hbox := HBoxContainer.new()
		hbox.set_anchors_preset(Control.PRESET_FULL_RECT)
		hbox.mouse_filter = Control.MOUSE_FILTER_IGNORE
		hbox.add_theme_constant_override(&"separation", 12)
		var pad := MarginContainer.new()
		pad.set_anchors_preset(Control.PRESET_FULL_RECT)
		pad.mouse_filter = Control.MOUSE_FILTER_IGNORE
		pad.add_theme_constant_override(&"margin_left", 10)
		pad.add_theme_constant_override(&"margin_right", 10)
		pad.add_theme_constant_override(&"margin_top", 8)
		pad.add_theme_constant_override(&"margin_bottom", 8)
		card_btn.add_child(pad)
		pad.add_child(hbox)

		var thumb := TextureRect.new()
		thumb.custom_minimum_size = Vector2(120, 90)
		thumb.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
		thumb.stretch_mode = TextureRect.STRETCH_KEEP_ASPECT_CENTERED
		thumb.mouse_filter = Control.MOUSE_FILTER_IGNORE
		hbox.add_child(thumb)

		var info_v := VBoxContainer.new()
		info_v.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		info_v.mouse_filter = Control.MOUSE_FILTER_IGNORE
		hbox.add_child(info_v)

		var header_lbl := Label.new()
		header_lbl.add_theme_font_size_override(&"font_size", 20)
		header_lbl.add_theme_color_override(&"font_color", Color(0.85, 0.92, 1.0))
		header_lbl.mouse_filter = Control.MOUSE_FILTER_IGNORE
		info_v.add_child(header_lbl)

		var summary_lbl := Label.new()
		summary_lbl.add_theme_font_size_override(&"font_size", 17)
		summary_lbl.add_theme_color_override(&"font_color", Color(0.75, 0.79, 0.86))
		summary_lbl.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
		summary_lbl.max_lines_visible = 2
		summary_lbl.mouse_filter = Control.MOUSE_FILTER_IGNORE
		info_v.add_child(summary_lbl)

		saveload_cards.append({
			"btn": card_btn,
			"thumb": thumb,
			"header": header_lbl,
			"summary": summary_lbl,
		})


func _build_confirm_overlay() -> void:
	confirm_overlay = Control.new()
	confirm_overlay.name = "ConfirmOverlay"
	confirm_overlay.visible = false
	confirm_overlay.set_anchors_preset(Control.PRESET_FULL_RECT)
	confirm_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	add_child(confirm_overlay)

	var dim := ColorRect.new()
	dim.color = Color(0, 0, 0, 0.65)
	dim.set_anchors_preset(Control.PRESET_FULL_RECT)
	dim.mouse_filter = Control.MOUSE_FILTER_STOP
	confirm_overlay.add_child(dim)

	var center := CenterContainer.new()
	center.set_anchors_preset(Control.PRESET_FULL_RECT)
	confirm_overlay.add_child(center)

	var panel := PanelContainer.new()
	panel.custom_minimum_size = Vector2(560, 240)
	var sb := StyleBoxFlat.new()
	sb.bg_color = Color(0.08, 0.11, 0.18, 0.97)
	sb.border_color = Color(0.45, 0.62, 0.88, 0.85)
	sb.set_border_width_all(2)
	sb.set_corner_radius_all(14)
	sb.set_content_margin_all(24)
	panel.add_theme_stylebox_override(&"panel", sb)
	center.add_child(panel)

	var v := VBoxContainer.new()
	v.add_theme_constant_override(&"separation", 20)
	panel.add_child(v)

	confirm_title_label = Label.new()
	confirm_title_label.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	confirm_title_label.add_theme_font_size_override(&"font_size", 26)
	v.add_child(confirm_title_label)

	confirm_msg_label = Label.new()
	confirm_msg_label.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	confirm_msg_label.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	confirm_msg_label.add_theme_font_size_override(&"font_size", 22)
	confirm_msg_label.size_flags_vertical = Control.SIZE_EXPAND_FILL
	v.add_child(confirm_msg_label)

	var btn_h := HBoxContainer.new()
	btn_h.alignment = BoxContainer.ALIGNMENT_CENTER
	btn_h.add_theme_constant_override(&"separation", 28)
	v.add_child(btn_h)

	confirm_ok_btn = Button.new()
	confirm_ok_btn.name = "ConfirmOkBtn"
	confirm_ok_btn.text = "确  定"
	confirm_ok_btn.custom_minimum_size = Vector2(180, 60)
	confirm_ok_btn.focus_mode = Control.FOCUS_NONE
	_style_button(confirm_ok_btn, Color(0.18, 0.44, 0.72, 0.98))
	confirm_ok_btn.pressed.connect(func(): _on_confirm_clicked(true))
	btn_h.add_child(confirm_ok_btn)

	confirm_cancel_btn = Button.new()
	confirm_cancel_btn.name = "ConfirmCancelBtn"
	confirm_cancel_btn.text = "取  消"
	confirm_cancel_btn.custom_minimum_size = Vector2(180, 60)
	confirm_cancel_btn.focus_mode = Control.FOCUS_NONE
	_style_button(confirm_cancel_btn, Color(0.28, 0.30, 0.36, 0.98))
	confirm_cancel_btn.pressed.connect(func(): _on_confirm_clicked(false))
	btn_h.add_child(confirm_cancel_btn)


func _build_backlog_overlay() -> void:
	backlog_overlay = Control.new()
	backlog_overlay.name = "BacklogOverlay"
	backlog_overlay.visible = false
	backlog_overlay.set_anchors_preset(Control.PRESET_FULL_RECT)
	backlog_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	add_child(backlog_overlay)

	var bg := ColorRect.new()
	bg.color = Color(0.03, 0.05, 0.09, 0.93)
	bg.set_anchors_preset(Control.PRESET_FULL_RECT)
	bg.mouse_filter = Control.MOUSE_FILTER_STOP
	backlog_overlay.add_child(bg)

	var margin := MarginContainer.new()
	margin.set_anchors_preset(Control.PRESET_FULL_RECT)
	margin.add_theme_constant_override(&"margin_left", 40)
	margin.add_theme_constant_override(&"margin_right", 40)
	margin.add_theme_constant_override(&"margin_top", 24)
	margin.add_theme_constant_override(&"margin_bottom", 24)
	backlog_overlay.add_child(margin)

	var v := VBoxContainer.new()
	v.add_theme_constant_override(&"separation", 14)
	margin.add_child(v)

	var top_h := HBoxContainer.new()
	v.add_child(top_h)

	var title := Label.new()
	title.text = "对话履历（点击右侧喇叭重播语音）"
	title.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	title.add_theme_font_size_override(&"font_size", 26)
	top_h.add_child(title)

	var close_btn := Button.new()
	close_btn.name = "BacklogCloseBtn"
	close_btn.text = "关闭履历"
	close_btn.custom_minimum_size = Vector2(140, 52)
	close_btn.focus_mode = Control.FOCUS_NONE
	_style_button(close_btn, Color(0.45, 0.16, 0.18, 0.95))
	close_btn.pressed.connect(func(): _apply_json(engine.close_backlog()))
	top_h.add_child(close_btn)

	backlog_scroll = ScrollContainer.new()
	backlog_scroll.size_flags_vertical = Control.SIZE_EXPAND_FILL
	backlog_scroll.horizontal_scroll_mode = ScrollContainer.SCROLL_MODE_DISABLED
	v.add_child(backlog_scroll)

	backlog_vbox = VBoxContainer.new()
	backlog_vbox.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	backlog_vbox.add_theme_constant_override(&"separation", 10)
	backlog_scroll.add_child(backlog_vbox)


func _build_missing_assets_overlay() -> void:
	missing_overlay = Control.new()
	missing_overlay.name = "MissingAssetsOverlay"
	missing_overlay.visible = false
	missing_overlay.set_anchors_preset(Control.PRESET_FULL_RECT)
	missing_overlay.mouse_filter = Control.MOUSE_FILTER_STOP
	add_child(missing_overlay)

	var bg := ColorRect.new()
	bg.color = Color(0.05, 0.07, 0.12, 0.98)
	bg.set_anchors_preset(Control.PRESET_FULL_RECT)
	missing_overlay.add_child(bg)

	var center := CenterContainer.new()
	center.set_anchors_preset(Control.PRESET_FULL_RECT)
	missing_overlay.add_child(center)

	var panel := PanelContainer.new()
	panel.custom_minimum_size = Vector2(760, 440)
	var sb := StyleBoxFlat.new()
	sb.bg_color = Color(0.09, 0.12, 0.19, 1.0)
	sb.set_corner_radius_all(14)
	sb.set_content_margin_all(28)
	panel.add_theme_stylebox_override(&"panel", sb)
	center.add_child(panel)

	var v := VBoxContainer.new()
	v.add_theme_constant_override(&"separation", 16)
	panel.add_child(v)

	var h := Label.new()
	h.text = "未检测到完整的游戏外置资产（BYOA）"
	h.add_theme_font_size_override(&"font_size", 28)
	v.add_child(h)

	var tip := Label.new()
	tip.text = "请通过 iPhone「文件」App 将以下 16 个原盘文件原样放入「我的 iPhone / 机动娼舰」根目录（或任意单层子目录，无需解包转码）：\nlcsebody1、lcsebody1.lst、SoundPackSEVo、SoundPackSEVo.lst、bgm01.ogg~bgm11.ogg、WenQuanYi_CNJP.ttf\n放好后切回本应用将自动重扫挂载。"
	tip.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	tip.add_theme_font_size_override(&"font_size", 20)
	v.add_child(tip)

	missing_list_label = Label.new()
	missing_list_label.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	missing_list_label.add_theme_font_size_override(&"font_size", 18)
	missing_list_label.add_theme_color_override(&"font_color", Color(1.0, 0.72, 0.65))
	missing_list_label.size_flags_vertical = Control.SIZE_EXPAND_FILL
	v.add_child(missing_list_label)

	var retry := Button.new()
	retry.text = "重新扫描资产目录"
	retry.custom_minimum_size = Vector2(240, 56)
	retry.focus_mode = Control.FOCUS_NONE
	_style_button(retry, Color(0.18, 0.45, 0.72, 1.0))
	retry.pressed.connect(_try_mount_assets)
	v.add_child(retry)


func _build_toast() -> void:
	toast_label = Label.new()
	toast_label.name = "ToastLabel"
	toast_label.visible = false
	toast_label.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	toast_label.add_theme_font_size_override(&"font_size", 22)
	toast_label.add_theme_color_override(&"font_color", Color(1.0, 0.96, 0.72))
	toast_label.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(toast_label)


func _style_button(btn: Button, bg: Color) -> void:
	var n := StyleBoxFlat.new()
	n.bg_color = bg
	n.border_color = Color(0.55, 0.72, 0.95, 0.55)
	n.set_border_width_all(1)
	n.set_corner_radius_all(8)
	var h := n.duplicate() as StyleBoxFlat
	h.bg_color = bg.lightened(0.15)
	var p := n.duplicate() as StyleBoxFlat
	p.bg_color = bg.darkened(0.12)
	var d := n.duplicate() as StyleBoxFlat
	d.bg_color = Color(0.08, 0.10, 0.14, 0.55)
	d.border_color = Color(0.32, 0.38, 0.48, 0.30)
	btn.add_theme_stylebox_override(&"normal", n)
	btn.add_theme_stylebox_override(&"hover", h)
	btn.add_theme_stylebox_override(&"pressed", p)
	btn.add_theme_stylebox_override(&"disabled", d)
	btn.add_theme_font_size_override(&"font_size", 20)
	btn.add_theme_color_override(&"font_color", Color.WHITE)
	btn.add_theme_color_override(&"font_disabled_color", Color(0.50, 0.55, 0.64, 0.72))


# ==================== BYOA 外置资产探测与字体动态加载 ====================

func _normalize_dir_path(p: String) -> String:
	var s := p.strip_edges()
	while s.length() > 1 and (s.ends_with("/") or s.ends_with("\\")):
		if s.length() == 3 and s[1] == ":":
			break
		s = s.substr(0, s.length() - 1)
	return s


func _collect_ios_asset_candidates() -> Array[String]:
	var raw_candidates: Array[String] = []
	var user_dir := _normalize_dir_path(OS.get_user_data_dir())
	if user_dir.is_empty():
		user_dir = _normalize_dir_path(ProjectSettings.globalize_path("user://"))
	var docs_dir := _normalize_dir_path(OS.get_system_dir(OS.SYSTEM_DIR_DOCUMENTS))

	# 遵循 iOS 铁律：OS.get_user_data_dir() 本身即 <App沙盒>/Documents
	if not user_dir.is_empty():
		raw_candidates.append(user_dir)
	if not docs_dir.is_empty():
		raw_candidates.append(docs_dir)
	if not user_dir.is_empty():
		raw_candidates.append(user_dir.path_join("1"))
		raw_candidates.append(user_dir.path_join("assets"))
		raw_candidates.append(user_dir.path_join("Victoire"))
		if DirAccess.dir_exists_absolute(user_dir):
			var da := DirAccess.open(user_dir)
			if da != null:
				da.list_dir_begin()
				var sub_names: Array[String] = []
				while true:
					var entry := da.get_next()
					if entry.is_empty():
						break
					if entry.begins_with(".") or entry == "victoire_saves":
						continue
					if da.current_is_dir():
						sub_names.append(entry)
				da.list_dir_end()
				sub_names.sort()
				for sub_name in sub_names:
					raw_candidates.append(user_dir.path_join(sub_name))

	var seen: Dictionary = {}
	var result: Array[String] = []
	for cand in raw_candidates:
		var norm := _normalize_dir_path(cand)
		if norm.is_empty() or seen.has(norm):
			continue
		seen[norm] = true
		result.append(norm)
	return result


func _resolve_asset_dir() -> String:
	var env_dir := OS.get_environment("VICTOIRE_ASSET_DIR")
	if not env_dir.is_empty() and DirAccess.dir_exists_absolute(env_dir):
		return env_dir
	# iOS 按顺序探测 user_dir、Documents、user_dir/1、user_dir/assets、user_dir/Victoire 及任意单层子目录
	if OS.has_feature("ios"):
		var candidates := _collect_ios_asset_candidates()
		if engine != null:
			for cand in candidates:
				if not DirAccess.dir_exists_absolute(cand):
					continue
				var probe_json: String = engine.probe_assets_json(cand)
				var probe: Variant = JSON.parse_string(probe_json)
				if probe is Dictionary and bool(probe.get("complete", false)):
					return cand
		var fallback_dir := _normalize_dir_path(OS.get_user_data_dir())
		if fallback_dir.is_empty():
			fallback_dir = _normalize_dir_path(ProjectSettings.globalize_path("user://"))
		return fallback_dir
	# Windows 调试优先挂载 iOS BYOA 精简测试目录 (raw_games/1)，其次回退原盘只读目录
	if DirAccess.dir_exists_absolute(DEFAULT_PC_IOS_ASSETS_DIR):
		return DEFAULT_PC_IOS_ASSETS_DIR
	if DirAccess.dir_exists_absolute(DEFAULT_PC_RAW_DIR):
		return DEFAULT_PC_RAW_DIR
	return ProjectSettings.globalize_path("user://assets")


func _resolve_save_dir() -> String:
	var env_save := OS.get_environment("VICTOIRE_SAVE_DIR")
	if not env_save.is_empty():
		DirAccess.make_dir_recursive_absolute(env_save)
		return env_save
	var dir := ProjectSettings.globalize_path("user://victoire_saves")
	DirAccess.make_dir_recursive_absolute(dir)
	return dir


func _try_mount_assets() -> void:
	if engine == null:
		return
	# 每次手动点击重扫或从后台切回（FOCUS_IN）时均重新扫描全部候选路径
	asset_root_dir = _resolve_asset_dir()
	var probe_json: String = engine.probe_assets_json(asset_root_dir)
	var probe: Variant = JSON.parse_string(probe_json)
	if not (probe is Dictionary) or not bool(probe.get("complete", false)):
		var missing: Array = probe.get("missing_files", []) if probe is Dictionary else ["资产探测异常"]
		_show_missing_overlay(missing)
		return

	missing_overlay.visible = false
	var snap_json: String = engine.mount_game(asset_root_dir, save_root_dir)
	var font_path: String = engine.get_font_path()
	_load_external_font(font_path)
	assets_mounted = true
	_apply_json(snap_json)


func _load_external_font(font_path: String) -> void:
	if font_path.is_empty() or not FileAccess.file_exists(font_path):
		return
	var ff := FontFile.new()
	var err := ff.load_dynamic_font(font_path)
	if err == OK:
		custom_font = ff
		var t := Theme.new()
		t.default_font = custom_font
		self.theme = t
		msg_label.add_theme_font_override(&"normal_font", custom_font)


func _show_missing_overlay(missing: Array) -> void:
	assets_mounted = false
	missing_overlay.visible = true
	var lines: PackedStringArray = PackedStringArray(["检测路径: %s" % asset_root_dir, "缺失文件:"])
	for m in missing:
		lines.append("  • %s" % str(m))
	missing_list_label.text = "\n".join(lines)


# ==================== 视口布局与单一坐标逆映射 ====================

func _layout_viewport() -> void:
	if stage_display == null:
		return
	var vp := get_viewport_rect().size
	if vp.x <= 0.0 or vp.y <= 0.0:
		return

	var screen_mode: int = int(last_snapshot.get("screen_mode", 0))
	var is_ui: bool = bool(last_snapshot.get("is_fullscreen_ui", true))
	var fill_bottom_align: bool = (screen_mode == 1) and (not is_ui)

	if fill_bottom_align:
		# 「全屏」接管为底对齐等比填满（保证底部 800x205 对话框 100% 完整可见）
		var scale_fill: float = maxf(vp.x / STAGE_W, vp.y / STAGE_H)
		var w := STAGE_W * scale_fill
		var h := STAGE_H * scale_fill
		stage_display.position = Vector2((vp.x - w) * 0.5, vp.y - h)
		stage_display.size = Vector2(w, h)
	else:
		# 默认强制 4:3 原比例居中（全屏 UI 态自动回退此处，零裁切）
		var scale_fit: float = minf(vp.x / STAGE_W, vp.y / STAGE_H)
		var w := STAGE_W * scale_fit
		var h := STAGE_H * scale_fit
		stage_display.position = Vector2((vp.x - w) * 0.5, (vp.y - h) * 0.5)
		stage_display.size = Vector2(w, h)

	# 两侧半透明侧栏停靠在左右安全区边缘
	var margin_x: float = 10.0
	if left_sidebar != null:
		var lw := left_sidebar.get_combined_minimum_size()
		left_sidebar.position = Vector2(margin_x, (vp.y - lw.y) * 0.5)
	if right_sidebar != null:
		var rw := right_sidebar.get_combined_minimum_size()
		right_sidebar.position = Vector2(vp.x - rw.x - margin_x, (vp.y - rw.y) * 0.5)
	if sidebar_toggle_btn != null:
		var tb_w := maxf(sidebar_toggle_btn.size.x, sidebar_toggle_btn.get_combined_minimum_size().x)
		sidebar_toggle_btn.position = Vector2(vp.x - tb_w - 10.0, 10.0)
	if cg_counter_panel != null:
		var cw := cg_counter_panel.get_combined_minimum_size()
		cg_counter_panel.position = Vector2(
			stage_display.position.x + stage_display.size.x - cw.x - 16.0,
			stage_display.position.y + 16.0
		)
	if toast_label != null:
		toast_label.position = Vector2(0, 18)
		toast_label.size = Vector2(vp.x, 36)


func screen_to_stage(screen_pos: Vector2) -> Vector2:
	var rel := screen_pos - stage_display.position
	if stage_display.size.x <= 0.0 or stage_display.size.y <= 0.0:
		return Vector2(-1, -1)
	return Vector2(rel.x / stage_display.size.x * STAGE_W, rel.y / stage_display.size.y * STAGE_H)


func stage_to_screen(stage_pos: Vector2) -> Vector2:
	return stage_display.position + Vector2(
		stage_pos.x / STAGE_W * stage_display.size.x,
		stage_pos.y / STAGE_H * stage_display.size.y
	)


# ==================== 单向快照消费与渲染同步 ====================

func _apply_json(json_str: String) -> Dictionary:
	var parsed: Variant = JSON.parse_string(json_str)
	if not (parsed is Dictionary):
		push_error("[Victoire] 快照 JSON 解析失败")
		return {}
	var snap: Dictionary = parsed
	if not bool(snap.get("ok", false)):
		push_error("[Victoire] VM 错误: %s" % str(snap.get("error", "")))
		return snap

	# 刚从纯净剧情舞台切入 RCLICK / 全屏 UI 前，趁 StageSubViewport 仍保留剧情画面立即抓取纯净 160x120 缩略图
	var prev_in_game := bool(last_snapshot.get("in_gameplay", false))
	var prev_in_rclick := bool(last_snapshot.get("in_rclick", false))
	var prev_is_ui := bool(last_snapshot.get("is_fullscreen_ui", true))
	var next_in_rclick := bool(snap.get("in_rclick", false))
	var next_is_ui := bool(snap.get("is_fullscreen_ui", true))
	if prev_in_game and not prev_in_rclick and not prev_is_ui and (next_in_rclick or next_is_ui):
		var captured := _capture_raw_viewport_thumb_png()
		if not captured.is_empty():
			cached_gameplay_thumb_png = captured

	# 检测是否发生全量舞台重置（返回标题/读档）与是否需要转场
	var has_stage_reset := false
	var pending_trans: Dictionary = {}
	var events: Array = snap.get("events", [])
	for ev in events:
		if ev is Dictionary:
			var ekind := str(ev.get("kind", ""))
			if ekind == "StageReset":
				has_stage_reset = true
			elif ekind == "Transition":
				var mode_s := str(ev.get("mode", "instant"))
				if mode_s == "crossfade" or mode_s == "rule_mask":
					pending_trans = ev

	if has_stage_reset:
		transition_active = false
		transition_rect.visible = false
		last_rendered_msg_key = ""

	# 快进模式下跳过同步 GPU 回读与转场动画（消除 A11 50ms 级联卡顿）
	var allow_transition := (not pending_trans.is_empty()) and (not has_stage_reset) and bool(snap.get("effects_enabled", true)) and (not bool(snap.get("skip_mode", false))) and (not autotest_mode)
	if allow_transition:
		_capture_prev_frame_for_transition()

	last_snapshot = snap
	_sync_layers(snap)
	_sync_events(events)
	_sync_dialogue(snap)
	_sync_stage_overlay(snap)
	_sync_overlays(snap)
	_sync_sidebar_visibility(snap)
	_layout_viewport()

	if allow_transition:
		_start_transition(pending_trans)

	# 刷新等待计时器
	var skind := str(snap.get("suspend_kind", ""))
	if skind == "wait_time":
		wait_timer = float(snap.get("wait_ms", 0)) / 1000.0
	elif skind == "wait_click" and int(snap.get("click_timeout_ms", -1)) > 0:
		wait_timer = float(snap.get("click_timeout_ms", 0)) / 1000.0
	else:
		wait_timer = 0.0
	auto_timer = 0.0
	return snap


func _sync_layers(snap: Dictionary) -> void:
	var layers: Array = snap.get("layers", [])
	var msgbox_hidden: bool = bool(snap.get("msgbox_hidden", false))

	for entry in layers:
		if not (entry is Dictionary):
			continue
		var idx: int = int(entry.get("index", -1))
		if idx < 0 or idx >= LAYER_COUNT:
			continue
		var node: TextureRect = layer_nodes[idx]
		var cleared: bool = bool(entry.get("cleared", false))
		var dirty: bool = bool(entry.get("texture_dirty", false))

		# SC 106 卸载图层：强制置空 texture 释放 GPU RID
		if cleared:
			node.texture = null
			layer_textures[idx] = null

		if dirty:
			var d: Dictionary = engine.fetch_layer_rgba(idx)
			if bool(d.get("ok", false)):
				var w: int = int(d.get("width", 0))
				var h: int = int(d.get("height", 0))
				var data: PackedByteArray = d.get("data", PackedByteArray())
				if w > 0 and h > 0 and data.size() == w * h * 4:
					var img := Image.create_from_data(w, h, false, Image.FORMAT_RGBA8, data)
					var tex := ImageTexture.create_from_image(img)
					layer_textures[idx] = tex
					node.texture = tex
					node.size = Vector2(float(w), float(h))

		var vis: bool = bool(entry.get("visible", false))
		if bool(entry.get("is_message_box_layer", false)) and msgbox_hidden:
			vis = false
		node.visible = vis and (node.texture != null)
		node.position = Vector2(float(entry.get("x", 0)), float(entry.get("y", 0)))


func _sync_events(events: Array) -> void:
	for ev in events:
		if not (ev is Dictionary):
			continue
		var kind := str(ev.get("kind", ""))
		match kind:
			"WindowTitle":
				DisplayServer.window_set_title(str(ev.get("title", "機動娼艦ヴィクトワール")))
			"LayerCleared", "StageReset":
				# 图层卸载与全量重同步已在 _sync_layers(snap) 中按最终快照的 cleared/texture_dirty 原子完成，
				# 严禁此处再次置空，避免同帧先 SC_106 卸载再 SC_18 加载新图时被反杀成黑屏！
				pass
			"AudioPlay":
				_play_audio(
					int(ev.get("channel", 0)),
					str(ev.get("name", "")),
					bool(ev.get("is_loop", false)),
					bool(ev.get("is_bgm", false))
				)
			"AudioStop", "AudioFadeOut":
				var ch := int(ev.get("channel", 0))
				_stop_audio(ch)
			"AudioVolume":
				var ch := int(ev.get("channel", 0))
				var vol := int(ev.get("volume", 100))
				var db := float(ev.get("db", 0.0))
				_apply_audio_volume(ch, vol, db)
			"AudioPan":
				var ch := int(ev.get("channel", 0))
				var pan := int(ev.get("pan", 0))
				_apply_audio_pan(ch, pan)
			"RequestExitGame":
				# 师父/用户裁决红线：严禁 exit(0)，安全返回标题页
				if assets_mounted and not autotest_mode:
					call_deferred(&"_safe_return_from_halt")


func _safe_return_from_halt() -> void:
	if engine != null:
		_apply_json(engine.return_to_title())


func _sync_dialogue(snap: Dictionary) -> void:
	var skind := str(snap.get("suspend_kind", ""))
	var hidden := bool(snap.get("msgbox_hidden", false))
	var win_vis := bool(snap.get("message_win_visible", false))
	var in_ui := bool(snap.get("is_fullscreen_ui", false))
	var show_msg := (not hidden) and win_vis and (not in_ui) and (skind == "wait_message" or skind == "wait_choice" or not str(snap.get("message_text", "")).is_empty())

	msg_label.visible = show_msg
	if not show_msg:
		return

	var text := str(snap.get("message_text", ""))
	var msg_key := "%s:%d:%s" % [str(snap.get("script_name", "")), int(snap.get("pc", 0)), text]
	if msg_key != last_rendered_msg_key:
		last_rendered_msg_key = msg_key
		msg_label.text = text
		typewriter_total_chars = msg_label.get_total_character_count()
		typewriter_elapsed = 0.0
		var instant := bool(snap.get("instant_text", false)) or int(snap.get("text_speed_ms", 40)) <= 0 or bool(snap.get("skip_mode", false)) or autotest_mode
		if instant:
			msg_label.visible_characters = -1
		else:
			msg_label.visible_characters = 0


func _sync_stage_overlay(snap: Dictionary) -> void:
	var chip_tex: Texture2D = null
	var map_items: Array = []
	var cmap: Variant = snap.get("clickable_map", null)
	if cmap is Dictionary:
		var cl := int(cmap.get("chip_layer", -1))
		if cl >= 0 and cl < LAYER_COUNT:
			chip_tex = layer_textures[cl]
		map_items = cmap.get("items", [])

	var sys_tex: Texture2D = null
	var sys_layer := int(snap.get("sys_button_layer", -1))
	if sys_layer >= 0 and sys_layer < LAYER_COUNT:
		sys_tex = layer_textures[sys_layer]
	var sys_btns: Array = []
	var msgbox_visible_now := layer_nodes[1].visible and not bool(snap.get("is_fullscreen_ui", false))
	if msgbox_visible_now:
		sys_btns = snap.get("sys_buttons", [])

	stage_overlay.reset_hover()
	stage_overlay.update_state(
		chip_tex,
		map_items,
		sys_tex,
		sys_btns,
		bool(snap.get("msgbox_hidden", false)) or not msgbox_visible_now,
		bool(snap.get("auto_mode", false)),
		bool(snap.get("skip_mode", false))
	)


func _sync_overlays(snap: Dictionary) -> void:
	var skind := str(snap.get("suspend_kind", ""))

	# 1. CG 鉴赏右上角非侵入式 当前/总数 计数器
	var cg_idx := int(snap.get("ocm_cg_index", 0))
	var cg_tot := int(snap.get("ocm_cg_total", 0))
	if cg_idx > 0 and cg_tot > 0:
		cg_counter_label.text = "%d / %d" % [cg_idx, cg_tot]
		cg_counter_panel.visible = true
	else:
		cg_counter_panel.visible = false

	# 1.5 RCLICK 全简体中文系统设置覆层（接管原生 77 热区日文位图，保留 100% 1:1 逻辑）
	if bool(snap.get("in_rclick", false)) and skind == "wait_clickable_map":
		_refresh_settings_overlay(snap)
		settings_overlay.visible = true
	else:
		settings_overlay.visible = false

	# 2. SC 79 选择支大按钮覆层
	if skind == "wait_choice":
		_show_choice_overlay(snap.get("choices", []))
	else:
		choice_overlay.visible = false
		choice_locked = false

	# 3. SC 97/99 100 格大卡片存读档覆层
	if skind == "wait_save_load":
		saveload_direct_mode = false
		saveload_is_save = bool(snap.get("save_load_is_save", false))
		saveload_current_page = int(snap.get("save_load_page", 0))
		_refresh_saveload_cards()
		saveload_overlay.visible = true
	elif not saveload_direct_mode:
		saveload_overlay.visible = false

	# 4. SC 77 模态确认弹窗（若未激活本地弹窗）
	if skind == "wait_confirm":
		local_confirm_action = Callable()
		confirm_title_label.text = str(snap.get("confirm_title", "确认"))
		confirm_msg_label.text = str(snap.get("confirm_message", ""))
		confirm_cancel_btn.visible = int(snap.get("confirm_type", 1)) != 0
		confirm_overlay.visible = true
	elif not local_confirm_action.is_valid():
		confirm_overlay.visible = false

	# 5. SC 82 履历覆层
	if skind == "wait_backlog":
		_refresh_backlog_list()
		backlog_overlay.visible = true
	else:
		backlog_overlay.visible = false


func _is_any_modal_open() -> bool:
	return settings_overlay.visible or saveload_overlay.visible or backlog_overlay.visible or choice_overlay.visible or confirm_overlay.visible or missing_overlay.visible


func _sync_sidebar_visibility(snap: Dictionary) -> void:
	var modal_open := _is_any_modal_open()
	if modal_open:
		_reset_touch_gestures()
	var show_bars := assets_mounted and (not sidebar_collapsed) and (not modal_open)
	left_sidebar.visible = show_bars
	right_sidebar.visible = show_bars
	sidebar_toggle_btn.visible = assets_mounted and (not modal_open)

	var in_game := bool(snap.get("in_gameplay", false))
	var in_reading := bool(snap.get("in_reading", in_game))
	var is_pre_title := bool(snap.get("is_pre_title", false))
	var in_rclick := bool(snap.get("in_rclick", false))
	var is_ui := bool(snap.get("is_fullscreen_ui", false))
	var in_adv := in_reading and (not in_rclick) and (not is_ui)
	var rclick_ok := bool(snap.get("right_click_enabled", false))
	var is_auto := bool(snap.get("auto_mode", false))
	var is_skip := bool(snap.get("skip_mode", false))

	if sidebar_buttons.has("menu"):
		sidebar_buttons["menu"].disabled = (not rclick_ok) and (not in_rclick)
	if sidebar_buttons.has("save"):
		sidebar_buttons["save"].disabled = not in_game
	if sidebar_buttons.has("load"):
		sidebar_buttons["load"].disabled = is_pre_title
	if sidebar_buttons.has("qsave"):
		sidebar_buttons["qsave"].disabled = not in_game
	if sidebar_buttons.has("qload"):
		sidebar_buttons["qload"].disabled = is_pre_title
	if sidebar_buttons.has("unlock"):
		sidebar_buttons["unlock"].disabled = is_pre_title
	if sidebar_buttons.has("auto"):
		sidebar_buttons["auto"].disabled = not in_adv
		sidebar_buttons["auto"].text = "自动[开]" if is_auto else "自  动"
	if sidebar_buttons.has("skip"):
		sidebar_buttons["skip"].disabled = not in_adv
		sidebar_buttons["skip"].text = "快进[开]" if is_skip else "快  进"
	if sidebar_buttons.has("log"):
		sidebar_buttons["log"].disabled = not in_adv
	if sidebar_buttons.has("voice"):
		sidebar_buttons["voice"].disabled = not in_adv
	if sidebar_buttons.has("hide"):
		sidebar_buttons["hide"].disabled = not in_adv
	if sidebar_buttons.has("reset"):
		sidebar_buttons["reset"].disabled = is_pre_title


# ==================== 转场 Shader（Crossfade / 5 规则图） ====================

func _capture_prev_frame_for_transition() -> void:
	var tex := stage_viewport.get_texture()
	if tex == null:
		return
	var img := tex.get_image()
	if img == null or img.is_empty():
		return
	if transition_prev_tex == null:
		transition_prev_tex = ImageTexture.create_from_image(img)
	else:
		transition_prev_tex.update(img)


func _start_transition(ev: Dictionary) -> void:
	if transition_prev_tex == null:
		return
	var mode_s := str(ev.get("mode", "instant"))
	var speed := maxi(int(ev.get("speed", 16)), 1)
	transition_duration = clampf(float(speed) / 48.0, 0.12, 0.9)
	transition_elapsed = 0.0
	transition_rect.texture = transition_prev_tex

	if mode_s == "rule_mask":
		var rname := str(ev.get("rule_mask_name", ""))
		var rtex := _get_rule_mask_texture(rname)
		if rtex != null:
			transition_mat.set_shader_parameter(&"mode", 2)
			transition_mat.set_shader_parameter(&"rule_tex", rtex)
		else:
			transition_mat.set_shader_parameter(&"mode", 1)
	else:
		transition_mat.set_shader_parameter(&"mode", 1)

	transition_mat.set_shader_parameter(&"progress", 0.0)
	transition_rect.visible = true
	transition_active = true


func _get_rule_mask_texture(mask_name: String) -> Texture2D:
	if mask_name.is_empty():
		return null
	var key := mask_name.to_lower()
	if rule_mask_cache.has(key):
		return rule_mask_cache[key]
	var d: Dictionary = engine.fetch_rule_mask_l8(mask_name)
	if not bool(d.get("ok", false)):
		return null
	var w := int(d.get("width", 0))
	var h := int(d.get("height", 0))
	var data: PackedByteArray = d.get("data", PackedByteArray())
	if w <= 0 or h <= 0 or data.size() != w * h:
		return null
	var img := Image.create_from_data(w, h, false, Image.FORMAT_L8, data)
	var tex := ImageTexture.create_from_image(img)
	rule_mask_cache[key] = tex
	return tex


# ==================== 4-Bus 音频与 SC 131/132 声像 Pan ====================

func _play_audio(channel: int, sound_name: String, is_loop: bool, is_bgm: bool) -> void:
	if channel < 0 or channel >= AUDIO_CHANNEL_COUNT:
		return
	var player: AudioStreamPlayer = audio_players[channel]
	if is_loop:
		audio_loop_tracks[channel] = {
			"name": sound_name,
			"is_bgm": is_bgm,
			"is_loop": true,
		}
	else:
		audio_loop_tracks[channel] = {}
	# 0 档静音直接禁播不解码（省 CPU/RAM；循环音轨已记录，取消静音时自动拉起播放）
	if audio_channel_volumes[channel] <= 0:
		player.stop()
		player.stream = null
		player.stream_paused = false
		return
	var raw: PackedByteArray = engine.fetch_audio_ogg(is_bgm, sound_name)
	if raw.is_empty():
		return
	var stream := AudioStreamOggVorbis.load_from_buffer(raw)
	if stream == null:
		return
	stream.loop = is_loop
	player.stream_paused = false
	player.stream = stream
	player.play()


func _stop_audio(channel: int) -> void:
	if channel < 0 or channel >= AUDIO_CHANNEL_COUNT:
		return
	audio_loop_tracks[channel] = {}
	var player: AudioStreamPlayer = audio_players[channel]
	player.stop()
	player.stream_paused = false
	player.stream = null
	if ch_in_range(channel):
		bg_paused_channels[channel] = false
	# 仅在 3 路 BGV (ch 5/6/7) 全部停播时归零复位 Pan，避免停一路拉偏另一路
	if (channel == 5 or channel == 6 or channel == 7) and bgv_panner != null:
		var any_bgv_active := audio_players[5].playing or audio_players[6].playing or audio_players[7].playing
		if not any_bgv_active:
			bgv_panner.pan = 0.0


func ch_in_range(ch: int) -> bool:
	return ch >= 0 and ch < bg_paused_channels.size()


func _stop_all_audio() -> void:
	for ch in range(AUDIO_CHANNEL_COUNT):
		_stop_audio(ch)


func _apply_audio_volume(channel: int, volume: int, db: float) -> void:
	if channel < 0 or channel >= AUDIO_CHANNEL_COUNT:
		return
	audio_channel_volumes[channel] = volume
	var player: AudioStreamPlayer = audio_players[channel]
	# 单声道直接设 player.volume_db 避免 SE/BGV 多通道互相覆写整条 Bus；独占 Bus (BGM/Voice) 同步 Bus 状态
	player.volume_db = -80.0 if volume <= 0 else db
	if channel == 0:
		var bgm_bus := AudioServer.get_bus_index(&"BGM")
		if bgm_bus >= 0:
			AudioServer.set_bus_mute(bgm_bus, volume <= 0)
			AudioServer.set_bus_volume_db(bgm_bus, 0.0)
	elif channel == 3:
		var voice_bus := AudioServer.get_bus_index(&"Voice")
		if voice_bus >= 0:
			AudioServer.set_bus_mute(voice_bus, volume <= 0)
			AudioServer.set_bus_volume_db(voice_bus, 0.0)
	var track: Dictionary = audio_loop_tracks[channel]
	var is_loop_track: bool = bool(track.get("is_loop", false))
	if volume <= 0:
		if is_loop_track and player.playing:
			player.stream_paused = true
		else:
			player.stop()
	else:
		if is_loop_track:
			if player.stream != null and player.stream_paused:
				player.stream_paused = false
			elif not player.playing and not str(track.get("name", "")).is_empty():
				_play_audio(channel, str(track.get("name", "")), true, bool(track.get("is_bgm", false)))


func _apply_audio_pan(channel: int, pan_raw: int) -> void:
	# DirectSound Pan (-10000..10000) 映射至 Godot AudioEffectPanner (-1.0..1.0)
	if (channel == 5 or channel == 6 or channel == 7) and bgv_panner != null:
		bgv_panner.pan = clampf(float(pan_raw) / 10000.0, -1.0, 1.0)


# ==================== 逐帧驱动（等待计时/打字机/Auto/Skip/转场） ====================

func _process(delta: float) -> void:
	if toast_timer > 0.0:
		toast_timer -= delta
		if toast_timer <= 0.0:
			toast_label.visible = false

	if transition_active:
		transition_elapsed += delta
		var p := clampf(transition_elapsed / transition_duration, 0.0, 1.0)
		transition_mat.set_shader_parameter(&"progress", p)
		if p >= 1.0:
			transition_active = false
			transition_rect.visible = false

	if not assets_mounted or engine == null or autotest_mode:
		return

	# 任意模态覆盖层（含直开存读档/本地确认框/履历/选项/设置）打开期间，自动冻结舞台演出与 Auto/Skip 时钟
	if _is_any_modal_open():
		return

	# 打字机逐字显示
	if msg_label.visible and msg_label.visible_characters >= 0 and msg_label.visible_characters < typewriter_total_chars:
		var spd_ms: int = maxi(int(last_snapshot.get("text_speed_ms", 40)), 1)
		typewriter_elapsed += delta * 1000.0
		var chars := int(typewriter_elapsed / float(spd_ms))
		if chars >= typewriter_total_chars:
			msg_label.visible_characters = -1
		else:
			msg_label.visible_characters = chars

	var skind := str(last_snapshot.get("suspend_kind", ""))

	# 定时等待（Logo/警示页/FLASH 停顿）
	if wait_timer > 0.0 and (skind == "wait_time" or skind == "wait_click"):
		wait_timer -= delta
		if wait_timer <= 0.0:
			_apply_json(engine.advance_automated())
			return

	# Skip 快进
	if bool(last_snapshot.get("skip_mode", false)) and (skind == "wait_message" or skind == "wait_time" or skind == "wait_click"):
		skip_timer += delta
		if skip_timer >= 0.05:
			skip_timer = 0.0
			_apply_json(engine.advance_automated())
			return

	# Auto 自动播放（等待文字显完且语音播完后计时推进）
	if bool(last_snapshot.get("auto_mode", false)) and skind == "wait_message":
		var text_done := msg_label.visible_characters < 0
		var voice_busy := audio_players[3].playing
		if text_done and not voice_busy:
			var auto_spd: int = int(last_snapshot.get("auto_speed", 200))
			var delay_sec := 0.35 + float(auto_spd) * 0.008
			auto_timer += delta
			if auto_timer >= delay_sec:
				auto_timer = 0.0
				_apply_json(engine.advance_automated())


# ==================== 覆层交互逻辑（SC 79 / 100 格大卡片 / 确认 / 履历 / 侧栏） ====================

func _show_choice_overlay(choices: Array) -> void:
	for child in choice_vbox.get_children():
		child.queue_free()
	choice_locked = false
	for i in range(choices.size()):
		var btn := Button.new()
		btn.name = "ChoiceBtn_%d" % i
		btn.text = str(choices[i])
		btn.custom_minimum_size = Vector2(680, 72)
		btn.focus_mode = Control.FOCUS_NONE
		_style_button(btn, Color(0.11, 0.19, 0.32, 0.96))
		btn.add_theme_font_size_override(&"font_size", 24)
		var idx := i
		btn.pressed.connect(func():
			if choice_locked:
				return
			choice_locked = true
			choice_overlay.visible = false
			_apply_json(engine.choose(idx))
		)
		choice_vbox.add_child(btn)
	choice_overlay.visible = true


func _open_direct_saveload(is_save: bool) -> void:
	if not assets_mounted:
		return
	if bool(last_snapshot.get("in_gameplay", false)) and not bool(last_snapshot.get("in_rclick", false)) and not bool(last_snapshot.get("is_fullscreen_ui", true)):
		var captured := _capture_raw_viewport_thumb_png()
		if not captured.is_empty():
			cached_gameplay_thumb_png = captured
	saveload_direct_mode = true
	saveload_is_save = is_save
	_refresh_saveload_cards()
	saveload_overlay.visible = true
	_sync_sidebar_visibility(last_snapshot)


func _format_local_unix_time(ts: int) -> String:
	var tz_bias_sec: int = int(Time.get_time_zone_from_system().get("bias", 0)) * 60
	return Time.get_datetime_string_from_unix_time(ts + tz_bias_sec, true)


func _refresh_special_slot_buttons() -> void:
	if saveload_qsave_btn == null or saveload_autosave_btn == null:
		return
	var raw_json: String = engine.get_special_slots_json()
	var arr: Variant = JSON.parse_string(raw_json)
	var q_item: Dictionary = {}
	var a_item: Dictionary = {}
	if arr is Array:
		for it in arr:
			if it is Dictionary:
				if str(it.get("kind", "")) == "quick":
					q_item = it
				elif str(it.get("kind", "")) == "auto":
					a_item = it

	var q_exists := bool(q_item.get("exists", false))
	var a_exists := bool(a_item.get("exists", false))
	if q_exists:
		var qdt := _format_local_unix_time(int(q_item.get("timestamp_unix", 0)))
		var qsum := str(q_item.get("summary_text", "")).substr(0, 18)
		saveload_qsave_btn.text = "快存槽 QSave  %s  %s" % [qdt, qsum]
	else:
		saveload_qsave_btn.text = "快存槽 QSave（空）— 点击写入" if saveload_is_save else "快存槽 QSave（暂无记录）"
	saveload_qsave_btn.disabled = (not saveload_is_save) and (not q_exists)

	if a_exists:
		var adt := _format_local_unix_time(int(a_item.get("timestamp_unix", 0)))
		var asum := str(a_item.get("summary_text", "")).substr(0, 18)
		saveload_autosave_btn.text = "自动保活 AutoSave  %s  %s" % [adt, asum]
	else:
		saveload_autosave_btn.text = "自动保活 AutoSave（切后台自动记录）"
	saveload_autosave_btn.disabled = saveload_is_save or (not a_exists)


func _on_special_qsave_clicked() -> void:
	if saveload_is_save:
		_show_local_confirm("快存确认", "确认覆盖独立快存槽（QSave）吗？", func():
			_on_quick_save()
			_refresh_special_slot_buttons()
		)
	else:
		_show_local_confirm("读取快存", "确认读取独立快存槽（QSave）吗？", func():
			saveload_direct_mode = false
			saveload_overlay.visible = false
			_on_quick_load()
		)


func _on_special_autosave_clicked() -> void:
	if saveload_is_save:
		return
	_show_local_confirm("读取自动保活存档", "确认读取自动保活槽（AutoSave）吗？", func():
		saveload_direct_mode = false
		saveload_overlay.visible = false
		_stop_all_audio()
		var res := _apply_json(engine.load_auto_save())
		if bool(res.get("ok", false)):
			_show_toast("已读取自动保活存档")
		else:
			_show_toast("暂无自动保活存档")
	)


func _refresh_saveload_cards() -> void:
	saveload_title.text = "保存进度 · 第%d页 (100格)" % (saveload_current_page + 1) if saveload_is_save else "读取进度 · 第%d页 (100格)" % (saveload_current_page + 1)
	for p in range(5):
		var bg := Color(0.22, 0.48, 0.78, 0.98) if p == saveload_current_page else Color(0.12, 0.18, 0.28, 0.95)
		_style_button(saveload_page_tabs[p], bg)
	_refresh_special_slot_buttons()

	var list_json: String = engine.list_save_slots_json(saveload_current_page)
	var list: Variant = JSON.parse_string(list_json)
	if not (list is Array):
		return

	for row in range(mini(list.size(), saveload_cards.size())):
		var item: Dictionary = list[row]
		var card: Dictionary = saveload_cards[row]
		var slot_no: int = int(item.get("slot", saveload_current_page * 20 + row))
		var exists: bool = bool(item.get("exists", false))
		var header: Label = card["header"]
		var summary: Label = card["summary"]
		var thumb: TextureRect = card["thumb"]
		var btn: Button = card["btn"]

		if exists:
			var ts := int(item.get("timestamp_unix", 0))
			var dt := _format_local_unix_time(ts)
			header.text = "No.%02d  %s" % [slot_no, dt]
			summary.text = str(item.get("summary_text", ""))
			btn.disabled = false
			if bool(item.get("has_thumbnail", false)):
				var png_bytes: PackedByteArray = engine.get_slot_thumbnail_png(slot_no)
				if not png_bytes.is_empty():
					var img := Image.new()
					if img.load_png_from_buffer(png_bytes) == OK:
						thumb.texture = ImageTexture.create_from_image(img)
					else:
						thumb.texture = null
				else:
					thumb.texture = null
			else:
				thumb.texture = null
		else:
			header.text = "No.%02d  —— 空槽位 ——" % slot_no
			summary.text = "点击保存当前进度" if saveload_is_save else "暂无存档数据"
			thumb.texture = null
			btn.disabled = not saveload_is_save


func _on_saveload_page_clicked(target_page: int) -> void:
	if target_page == saveload_current_page:
		return
	if saveload_direct_mode:
		saveload_current_page = target_page
		_refresh_saveload_cards()
		return
	# 同步推进脚本内部页码 COM[886]（20=下一页, 21=上一页）
	var guard := 0
	while int(last_snapshot.get("save_load_page", 0)) != target_page and guard < 6:
		guard += 1
		var cur := int(last_snapshot.get("save_load_page", 0))
		var action := 20 if ((target_page - cur + 5) % 5) <= 2 else 21
		_apply_json(engine.save_load_select(action))


func _on_saveload_card_clicked(row_idx: int) -> void:
	var slot_no := saveload_current_page * 20 + row_idx
	if saveload_direct_mode:
		var msg := "确认保存到 No.%02d 吗？" % slot_no if saveload_is_save else "确认读取 No.%02d 吗？" % slot_no
		_show_local_confirm("确认操作", msg, func():
			if saveload_is_save:
				var thumb := capture_stage_thumbnail_png()
				_apply_json(engine.direct_save_slot(slot_no, thumb))
				_show_toast("已保存至 No.%02d" % slot_no)
				_refresh_saveload_cards()
			else:
				saveload_direct_mode = false
				saveload_overlay.visible = false
				_stop_all_audio()
				_apply_json(engine.direct_load_slot(slot_no))
				_show_toast("已读取 No.%02d" % slot_no)
		)
	else:
		# 脚本态（RCSL / _LOADATTITLE）：如果是保存模式先附带缩略图写入，并走原版 SC_77 确认流
		if saveload_is_save:
			# 先通过脚本确认流弹出 No:X 要保存吗？，确认后再补写实时缩略图
			_apply_json(engine.save_load_select(row_idx))
		else:
			_apply_json(engine.save_load_select(row_idx))


func _on_saveload_close() -> void:
	if saveload_direct_mode:
		saveload_direct_mode = false
		saveload_overlay.visible = false
		_sync_sidebar_visibility(last_snapshot)
	else:
		_apply_json(engine.save_load_select(22))


func _show_local_confirm(title: String, msg: String, on_ok: Callable) -> void:
	local_confirm_action = on_ok
	confirm_title_label.text = title
	confirm_msg_label.text = msg
	confirm_cancel_btn.visible = true
	confirm_overlay.visible = true


func _on_confirm_clicked(confirmed: bool) -> void:
	if local_confirm_action.is_valid():
		var cb := local_confirm_action
		local_confirm_action = Callable()
		confirm_overlay.visible = false
		if confirmed:
			cb.call()
		return
	var prev_msg := str(last_snapshot.get("confirm_message", ""))
	confirm_overlay.visible = false
	_apply_json(engine.respond_confirm(confirmed))
	# 若刚完成原版 RCSL 保存确认，顺手补写当前舞台 160x120 缩略图
	if confirmed and prev_msg.contains("要保存吗"):
		var re := RegEx.new()
		re.compile("No:(\\d+)")
		var m := re.search(prev_msg)
		if m != null:
			var slot_no := int(m.get_string(1))
			engine.direct_save_slot(slot_no, capture_stage_thumbnail_png())
			_refresh_saveload_cards()


func _refresh_backlog_list() -> void:
	for child in backlog_vbox.get_children():
		child.queue_free()
	var json_s: String = engine.get_backlog_json()
	var arr: Variant = JSON.parse_string(json_s)
	if not (arr is Array):
		return
	for entry in arr:
		if not (entry is Dictionary):
			continue
		var panel := PanelContainer.new()
		var sb := StyleBoxFlat.new()
		sb.bg_color = Color(0.09, 0.13, 0.21, 0.90)
		sb.set_corner_radius_all(8)
		sb.set_content_margin_all(12)
		panel.add_theme_stylebox_override(&"panel", sb)

		var h := HBoxContainer.new()
		h.add_theme_constant_override(&"separation", 14)
		panel.add_child(h)

		var lbl := Label.new()
		lbl.text = str(entry.get("text", ""))
		lbl.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
		lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		lbl.add_theme_font_size_override(&"font_size", 22)
		h.add_child(lbl)

		var voice := str(entry.get("voice", ""))
		if not voice.is_empty():
			var idx := int(entry.get("index", 0))
			var vbtn := Button.new()
			vbtn.text = "重播语音"
			vbtn.custom_minimum_size = Vector2(116, 52)
			vbtn.focus_mode = Control.FOCUS_NONE
			_style_button(vbtn, Color(0.18, 0.42, 0.68, 0.95))
			vbtn.pressed.connect(func(): _apply_json(engine.replay_backlog_voice(idx)))
			h.add_child(vbtn)

		backlog_vbox.add_child(panel)

	await get_tree().process_frame
	if backlog_scroll != null:
		backlog_scroll.scroll_vertical = int(backlog_scroll.get_v_scroll_bar().max_value)


func _on_sidebar_menu() -> void:
	if bool(last_snapshot.get("in_rclick", false)):
		_apply_json(engine.cancel_map())
	else:
		_apply_json(engine.open_rclick_menu())


func _on_quick_save() -> void:
	var res := _apply_json(engine.quick_save(capture_stage_thumbnail_png()))
	if bool(res.get("ok", false)):
		_show_toast("快存完成（独立 QSave 槽）")


func _on_quick_load() -> void:
	var raw_json: String = engine.get_special_slots_json()
	var arr: Variant = JSON.parse_string(raw_json)
	var has_q := false
	if arr is Array:
		for it in arr:
			if it is Dictionary and str(it.get("kind", "")) == "quick" and bool(it.get("exists", false)):
				has_q = true
	if not has_q:
		_show_toast("暂无快存记录")
		return
	_stop_all_audio()
	var res := _apply_json(engine.quick_load())
	if bool(res.get("ok", false)):
		_show_toast("已读取快存")


func _on_open_backlog() -> void:
	if str(last_snapshot.get("suspend_kind", "")) == "wait_backlog":
		_apply_json(engine.close_backlog())
	else:
		_apply_json(engine.enter_backlog())


func _on_unlock_gallery_prompt() -> void:
	_show_local_confirm(
		"一键全鉴赏解锁",
		"将解锁通关标题 6 键、全部 92 组 CG 差分与 63 幕 H 回想（不影响手动存档）。确定吗？",
		func():
			_apply_json(engine.unlock_all_gallery())
			if str(last_snapshot.get("script_name", "")).to_lower() == "_title":
				_apply_json(engine.return_to_title())
			_show_toast("已解锁全部鉴赏内容")
	)


func _on_reset_gallery_prompt() -> void:
	_show_local_confirm(
		"重置鉴赏与已读进度",
		"将清空 CG/回想/已读进度并保留音量与显示设置（不影响手动存档）。确定吗？",
		func():
			_apply_json(engine.reset_gallery())
			if str(last_snapshot.get("script_name", "")).to_lower() == "_title":
				_apply_json(engine.return_to_title())
			_show_toast("已重置鉴赏与已读进度")
	)


func _toggle_sidebars() -> void:
	sidebar_collapsed = not sidebar_collapsed
	sidebar_toggle_btn.text = "展开侧栏" if sidebar_collapsed else "收起侧栏"
	_sync_sidebar_visibility(last_snapshot)


func _show_toast(msg: String) -> void:
	toast_label.text = msg
	toast_label.visible = true
	toast_timer = 2.2


func _capture_raw_viewport_thumb_png() -> PackedByteArray:
	if stage_viewport == null:
		return PackedByteArray()
	var tex := stage_viewport.get_texture()
	if tex == null:
		return PackedByteArray()
	var img := tex.get_image()
	if img == null or img.is_empty():
		return PackedByteArray()
	img.resize(160, 120, Image.INTERPOLATE_BILINEAR)
	return img.save_png_to_buffer()


func capture_stage_thumbnail_png() -> PackedByteArray:
	# 若当前位于 RCLICK 设置页、存读档覆层或任何全屏 UI 态，严禁把菜单画面截进存档缩略图，
	# 必须优先返回进入菜单前缓存的纯净剧情主舞台缩略图。
	var in_rclick := bool(last_snapshot.get("in_rclick", false))
	var is_ui := bool(last_snapshot.get("is_fullscreen_ui", false))
	if (in_rclick or is_ui or saveload_overlay.visible) and not cached_gameplay_thumb_png.is_empty():
		return cached_gameplay_thumb_png
	var fresh := _capture_raw_viewport_thumb_png()
	if not fresh.is_empty() and bool(last_snapshot.get("in_gameplay", false)) and not in_rclick and not is_ui:
		cached_gameplay_thumb_png = fresh
	return fresh


# ==================== 双轨触控手势与键鼠输入（防误触、防穿透、防高亮粘连） ====================

func _reset_touch_gestures() -> void:
	active_touches.clear()
	ui_touch_ids.clear()
	multi_touch_latched = false
	swipe_active = false
	swipe_consumed = false


func _is_point_on_hud_ui(screen_pos: Vector2) -> bool:
	if left_sidebar != null and left_sidebar.visible and left_sidebar.get_global_rect().has_point(screen_pos):
		return true
	if right_sidebar != null and right_sidebar.visible and right_sidebar.get_global_rect().has_point(screen_pos):
		return true
	if sidebar_toggle_btn != null and sidebar_toggle_btn.visible and sidebar_toggle_btn.get_global_rect().has_point(screen_pos):
		return true
	return false


func _input(event: InputEvent) -> void:
	# 优先在 _input 层追踪任意手指抬起清理，杜绝覆层弹出截断释放事件导致的幽灵手指锁死！
	if event is InputEventScreenTouch:
		var te := event as InputEventScreenTouch
		if not te.pressed:
			if ui_touch_ids.has(te.index):
				# 标记仍在 ui_touch_ids 中留给 _unhandled_input 识别后移除，或若覆层已打开直接清空
				if _is_any_modal_open():
					ui_touch_ids.erase(te.index)
			elif _is_any_modal_open():
				active_touches.erase(te.index)
				if active_touches.is_empty():
					multi_touch_latched = false
					swipe_active = false
					swipe_consumed = false

	# 模态覆盖层（简体中文设置页 / 存读档 / 履历）打开时支持 PC 右键与 ESC 快捷返回
	if not assets_mounted or engine == null or confirm_overlay.visible or missing_overlay.visible:
		return
	var is_cancel := false
	if event is InputEventMouseButton:
		var mb := event as InputEventMouseButton
		if mb.device != InputEvent.DEVICE_ID_EMULATION and mb.button_index == MOUSE_BUTTON_RIGHT and mb.pressed:
			is_cancel = true
	elif event is InputEventKey:
		var ke := event as InputEventKey
		if ke.pressed and not ke.echo and ke.keycode == KEY_ESCAPE:
			is_cancel = true
	if not is_cancel:
		return
	if backlog_overlay.visible:
		_apply_json(engine.close_backlog())
		get_viewport().set_input_as_handled()
	elif saveload_overlay.visible:
		_on_saveload_close()
		get_viewport().set_input_as_handled()
	elif settings_overlay.visible:
		_click_rclick_hotspot(74)
		get_viewport().set_input_as_handled()


func _unhandled_input(event: InputEvent) -> void:
	if not assets_mounted or engine == null:
		return
	# 包含 backlog_overlay，彻底杜绝履历内上滑滚动误关履历
	if _is_any_modal_open():
		return

	# 1. 多指触控处理（严格隔离侧栏 HUD 触点 + 多指计数锁存，杜绝按钮同帧穿透反杀与末指派生点击！）
	if event is InputEventScreenTouch:
		var te := event as InputEventScreenTouch
		if te.device == InputEvent.DEVICE_ID_EMULATION:
			return
		if te.pressed:
			# Godot 4 Button 仅消费合成 MouseButton 而不消费原始 ScreenTouch，必须在此显式屏蔽侧栏落点！
			if _is_point_on_hud_ui(te.position):
				ui_touch_ids[te.index] = true
				return
			active_touches[te.index] = te.position
			if active_touches.size() >= 2:
				multi_touch_latched = true
				swipe_active = false
			elif active_touches.size() == 1:
				var vp_h := get_viewport_rect().size.y
				# 避开底边 36px iOS 系统 Home Indicator 区域
				swipe_active = te.position.y < (vp_h - 36.0)
				swipe_start_pos = te.position
				swipe_consumed = false
		else:
			if ui_touch_ids.has(te.index):
				ui_touch_ids.erase(te.index)
				return
			if not active_touches.has(te.index):
				return
			active_touches.erase(te.index)
			stage_overlay.reset_hover()
			if multi_touch_latched:
				if active_touches.is_empty():
					multi_touch_latched = false
					_handle_two_finger_tap()
				return
			if swipe_consumed:
				swipe_active = false
				swipe_consumed = false
				return
			swipe_active = false
			if _is_point_on_hud_ui(te.position):
				return
			_handle_primary_tap(te.position)
		return

	if event is InputEventScreenDrag:
		var de := event as InputEventScreenDrag
		if de.device == InputEvent.DEVICE_ID_EMULATION:
			return
		if ui_touch_ids.has(de.index) or not active_touches.has(de.index):
			return
		active_touches[de.index] = de.position
		if not multi_touch_latched and swipe_active and not swipe_consumed:
			var dy := swipe_start_pos.y - de.position.y
			var dx := absf(de.position.x - swipe_start_pos.x)
			var can_backlog := bool(last_snapshot.get("in_reading", false)) and not bool(last_snapshot.get("is_fullscreen_ui", true))
			if can_backlog and dy > 90.0 and dy > dx * 1.5:
				swipe_consumed = true
				_on_open_backlog()
		return

	# 2. 桌面 PC 鼠标支持（严格屏蔽触摸模拟鼠标事件 DEVICE_ID_EMULATION，杜绝 iOS 双重触发与手势冲突！）
	if event is InputEventMouseMotion:
		var mm := event as InputEventMouseMotion
		if mm.device == InputEvent.DEVICE_ID_EMULATION:
			return
		stage_overlay.set_hover_stage_pos(screen_to_stage(mm.position))
		return

	if event is InputEventMouseButton:
		var mb := event as InputEventMouseButton
		if mb.device == InputEvent.DEVICE_ID_EMULATION:
			return
		if mb.button_index == MOUSE_BUTTON_LEFT and mb.pressed:
			_handle_primary_tap(mb.position)
		elif mb.button_index == MOUSE_BUTTON_LEFT and not mb.pressed:
			stage_overlay.reset_hover()
		elif mb.button_index == MOUSE_BUTTON_RIGHT and mb.pressed:
			_handle_right_click()
		elif mb.button_index == MOUSE_BUTTON_WHEEL_UP and mb.pressed:
			if str(last_snapshot.get("suspend_kind", "")) == "wait_message":
				_on_open_backlog()
		elif mb.button_index == MOUSE_BUTTON_WHEEL_DOWN and mb.pressed:
			if str(last_snapshot.get("suspend_kind", "")) == "wait_message":
				_handle_primary_tap(stage_to_screen(Vector2(400, 500)))
		return

	# 3. 键盘快捷（Windows 试玩友好）
	if event is InputEventKey:
		var ke := event as InputEventKey
		if ke.pressed and not ke.echo:
			if ke.keycode == KEY_SPACE or ke.keycode == KEY_ENTER:
				_handle_primary_tap(stage_to_screen(Vector2(400, 500)))
			elif ke.keycode == KEY_ESCAPE:
				_handle_right_click()


func _handle_primary_tap(screen_pos: Vector2) -> void:
	if backlog_overlay.visible:
		return
	var skind := str(last_snapshot.get("suspend_kind", ""))
	var stage_pos := screen_to_stage(screen_pos)

	# 热区菜单态（标题 / RCLICK / CG / 回想 / 音乐室）：优先命中热区，不被残留状态或转场拦截
	if skind == "wait_clickable_map":
		var hit: int = engine.hit_test_map(int(stage_pos.x), int(stage_pos.y))
		if hit >= 0:
			if transition_active:
				transition_active = false
				transition_rect.visible = false
			stage_overlay.reset_hover()
			_apply_json(engine.click_map_item(hit))
		return

	# 规则：Auto / Skip 模式下单击屏幕任意处立即停止！
	if bool(last_snapshot.get("auto_mode", false)):
		_apply_json(engine.toggle_auto_mode())
		return
	if bool(last_snapshot.get("skip_mode", false)):
		_apply_json(engine.toggle_skip_mode())
		return

	# 若正在隐藏消息框，单击立即恢复消息框显示
	if bool(last_snapshot.get("msgbox_hidden", false)):
		_apply_json(engine.toggle_hide_msgbox())
		return

	# 原生 5 枚 HUD 系统按钮命中检测（扩大容差）
	var sys_hit: int = stage_overlay.hit_test_sys_button(stage_pos)
	if sys_hit >= 0:
		stage_overlay.reset_hover()
		_apply_json(engine.trigger_sys_button(sys_hit))
		return

	# 正在打字机逐字显示：单击立刻显示完整句，再点翻页
	if skind == "wait_message" and msg_label.visible and msg_label.visible_characters >= 0 and msg_label.visible_characters < typewriter_total_chars:
		msg_label.visible_characters = -1
		return

	# 正在转场：若允许跳过则立即完成
	if transition_active:
		transition_active = false
		transition_rect.visible = false
		return

	if skind == "wait_message" or skind == "wait_time" or skind == "wait_click":
		_apply_json(engine.advance_click())


func _handle_right_click() -> void:
	# PC 原版 1:1 右键语义：关闭履历 -> 退出 RCLICK -> 恢复隐框 -> 游玩态呼出 RCLICK 系统设置
	if backlog_overlay.visible:
		_apply_json(engine.close_backlog())
		return
	if bool(last_snapshot.get("msgbox_hidden", false)):
		_apply_json(engine.toggle_hide_msgbox())
		return
	var skind := str(last_snapshot.get("suspend_kind", ""))
	if skind == "wait_clickable_map" and bool(last_snapshot.get("in_rclick", false)):
		_apply_json(engine.cancel_map())
		return
	if bool(last_snapshot.get("in_gameplay", false)) and bool(last_snapshot.get("right_click_enabled", false)):
		_apply_json(engine.open_rclick_menu())


func _handle_two_finger_tap() -> void:
	# 手机双指轻点语义：关闭履历 -> 退出 RCLICK -> 游玩态双指隐藏/恢复 UI
	if backlog_overlay.visible:
		_apply_json(engine.close_backlog())
		return
	var skind := str(last_snapshot.get("suspend_kind", ""))
	if skind == "wait_clickable_map" and bool(last_snapshot.get("in_rclick", false)):
		_apply_json(engine.cancel_map())
		return
	if bool(last_snapshot.get("in_gameplay", false)) and not bool(last_snapshot.get("is_fullscreen_ui", false)):
		_apply_json(engine.toggle_hide_msgbox())


# ==================== 切后台保活、暂停音频、排空纹理与缺包重扫 ====================

func _notification(what: int) -> void:
	match what:
		NOTIFICATION_APPLICATION_PAUSED:
			_on_app_paused()
		NOTIFICATION_APPLICATION_RESUMED:
			_on_app_resumed()
		NOTIFICATION_APPLICATION_FOCUS_IN:
			# 架构蓝图规定：仅在未挂载缺包态下监听 FOCUS_IN 自动重扫
			if not assets_mounted and engine != null:
				_try_mount_assets()


func _on_app_paused() -> void:
	_reset_touch_gestures()
	for ch in range(AUDIO_CHANNEL_COUNT):
		var p := audio_players[ch]
		if p.playing and not p.stream_paused:
			audio_paused_positions[ch] = p.get_playback_position()
			p.stream_paused = true
			bg_paused_channels[ch] = true
		else:
			bg_paused_channels[ch] = false
	if assets_mounted and engine != null:
		engine.on_app_paused(capture_stage_thumbnail_png())


func _on_app_resumed() -> void:
	for ch in range(AUDIO_CHANNEL_COUNT):
		var p := audio_players[ch]
		if bg_paused_channels[ch]:
			bg_paused_channels[ch] = false
			if p.stream_paused and audio_channel_volumes[ch] > 0:
				p.stream_paused = false
	if assets_mounted and engine != null:
		_apply_json(engine.get_snapshot_json(true))


func _exit_tree() -> void:
	_stop_all_audio()
	rule_mask_cache.clear()
	transition_prev_tex = null
	for i in range(layer_nodes.size()):
		if layer_nodes[i] != null:
			layer_nodes[i].texture = null
	for i in range(layer_textures.size()):
		layer_textures[i] = null
	if stage_overlay != null:
		stage_overlay.chip_texture = null
		stage_overlay.sys_btn_texture = null
