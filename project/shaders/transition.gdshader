shader_type canvas_item;

// 严格兼容 Godot 4.3 gl_compatibility / iOS Metal 的 Crossfade + 规则图渐变 Shader
// mode = 0: 关闭; mode = 1: Crossfade; mode = 2: RuleMask (aa/bb/dd/ee/dd2)
uniform int mode = 0;
uniform float progress : hint_range(0.0, 1.0) = 1.0;
uniform float softness : hint_range(0.01, 0.5) = 0.12;
uniform sampler2D rule_tex : filter_linear, repeat_disable;

void fragment() {
	vec4 prev_col = texture(TEXTURE, UV);
	if (mode == 0) {
		COLOR = vec4(0.0);
	} else if (mode == 1) {
		// 旧帧从 1.0 淡出到 0.0，平滑露出下方新帧
		COLOR = vec4(prev_col.rgb, prev_col.a * (1.0 - progress));
	} else {
		// 规则遮罩图渐变：灰度值越小的像素越先切到新帧
		float rule_val = texture(rule_tex, UV).r;
		float edge = progress * (1.0 + softness) - softness;
		float keep_prev = smoothstep(edge, edge + softness, rule_val);
		COLOR = vec4(prev_col.rgb, prev_col.a * keep_prev);
	}
}
