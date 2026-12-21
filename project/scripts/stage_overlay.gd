extends Control
class_name StageOverlay

## 零动态节点直绘层：在 800x600 舞台上按 LCSE 3 态切图规则绘制 ClickableMap 与 5 枚原生 HUD 按钮
## 实证 3 态列宽规则：
## - col 0 (sx + 0 * w): 禁用 / 锁定 / 未解锁态
## - col 1 (sx + 1 * w): 启用默认态
## - col 2 (sx + 2 * w): 悬停 / 按下高亮态（抬指/切页立刻复位防高亮粘连）

var chip_texture: Texture2D = null
var sys_btn_texture: Texture2D = null
var clickable_items: Array = []
var sys_buttons: Array = []
var hover_map_idx: int = -1
var hover_sys_btn_id: int = -1
var msgbox_hidden: bool = false
var auto_mode: bool = false
var skip_mode: bool = false


func _ready() -> void:
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	set_anchors_preset(Control.PRESET_FULL_RECT)


func reset_hover() -> void:
	if hover_map_idx != -1 or hover_sys_btn_id != -1:
		hover_map_idx = -1
		hover_sys_btn_id = -1
		queue_redraw()


func update_state(
	p_chip_tex: Texture2D,
	p_map_items: Array,
	p_sys_tex: Texture2D,
	p_sys_buttons: Array,
	p_msgbox_hidden: bool,
	p_auto: bool,
	p_skip: bool
) -> void:
	chip_texture = p_chip_tex
	clickable_items = p_map_items
	sys_btn_texture = p_sys_tex
	sys_buttons = p_sys_buttons
	msgbox_hidden = p_msgbox_hidden
	auto_mode = p_auto
	skip_mode = p_skip
	queue_redraw()


func set_hover_stage_pos(stage_pos: Vector2) -> void:
	var new_map_idx: int = -1
	for item in clickable_items:
		if bool(item.get("enabled", false)):
			var r := Rect2(
				float(item.get("dx", 0)),
				float(item.get("dy", 0)),
				float(item.get("w", 0)),
				float(item.get("h", 0))
			)
			if r.has_point(stage_pos):
				new_map_idx = int(item.get("index", -1))
				break

	var new_sys_id: int = -1
	if not msgbox_hidden:
		for btn in sys_buttons:
			if bool(btn.get("visible", false)) and bool(btn.get("enabled", false)):
				# 为 5 枚原生右侧 HUD 小按钮扩大触控容差 (+6px)
				var r := Rect2(
					float(btn.get("dx", 0)) - 6.0,
					float(btn.get("dy", 0)) - 4.0,
					float(btn.get("w", 0)) + 12.0,
					float(btn.get("h", 0)) + 8.0
				)
				if r.has_point(stage_pos):
					new_sys_id = int(btn.get("id", -1))
					break

	if new_map_idx != hover_map_idx or new_sys_id != hover_sys_btn_id:
		hover_map_idx = new_map_idx
		hover_sys_btn_id = new_sys_id
		queue_redraw()


func hit_test_sys_button(stage_pos: Vector2) -> int:
	if msgbox_hidden:
		return -1
	for btn in sys_buttons:
		if bool(btn.get("visible", false)) and bool(btn.get("enabled", false)):
			var r := Rect2(
				float(btn.get("dx", 0)) - 6.0,
				float(btn.get("dy", 0)) - 4.0,
				float(btn.get("w", 0)) + 12.0,
				float(btn.get("h", 0)) + 8.0
			)
			if r.has_point(stage_pos):
				return int(btn.get("id", -1))
	return -1


func _draw() -> void:
	# 1. 绘制 ClickableMap（标题 / RCLICK 77 热区 / CG / H 回想 / 音乐室）
	if chip_texture != null and not clickable_items.is_empty():
		var tex_size := chip_texture.get_size()
		for item in clickable_items:
			var dx := float(item.get("dx", 0))
			var dy := float(item.get("dy", 0))
			var sx := float(item.get("sx", 0))
			var sy := float(item.get("sy", 0))
			var w := float(item.get("w", 0))
			var h := float(item.get("h", 0))
			if w <= 0.0 or h <= 0.0:
				continue
			var enabled := bool(item.get("enabled", false))
			var idx := int(item.get("index", -1))
			var col: int = 0
			if enabled:
				col = 2 if idx == hover_map_idx else 1
			var src_x := sx + float(col) * w
			if src_x + w > tex_size.x:
				src_x = sx
			var src_rect := Rect2(src_x, sy, w, h)
			var dst_rect := Rect2(dx, dy, w, h)
			draw_texture_rect_region(chip_texture, dst_rect, src_rect)

	# 2. 绘制消息框右侧 5 枚原生系统 HUD 按钮（随隐框联动隐藏）
	if sys_btn_texture != null and not msgbox_hidden and not sys_buttons.is_empty():
		var tex_size := sys_btn_texture.get_size()
		for btn in sys_buttons:
			if not bool(btn.get("visible", false)):
				continue
			var dx := float(btn.get("dx", 0))
			var dy := float(btn.get("dy", 0))
			var sx := float(btn.get("sx", 0))
			var sy := float(btn.get("sy", 0))
			var w := float(btn.get("w", 0))
			var h := float(btn.get("h", 0))
			if w <= 0.0 or h <= 0.0:
				continue
			var id := int(btn.get("id", -1))
			var enabled := bool(btn.get("enabled", false))
			var is_toggled_active := (id == 3 and auto_mode) or (id == 1 and skip_mode)
			var col: int = 0
			if enabled:
				col = 2 if (id == hover_sys_btn_id or is_toggled_active) else 1
			var src_x := sx + float(col) * w
			if src_x + w > tex_size.x:
				src_x = sx
			draw_texture_rect_region(sys_btn_texture, Rect2(dx, dy, w, h), Rect2(src_x, sy, w, h))
