// Two presented planes as one image (compose.rs), the console's display rule: the second plane (the
// interface) goes over the first (the scene), each scaled to the display (VIctory `compose.rs`, the
// codec-d/cool_fox fork reference).
//
// The overlay is taken as premultiplied: its rgb is added over the scene attenuated by (1 - alpha).
// Each plane is sampled inside its uv window (the console's source view rectangle): window offset in
// push.xy, scale in push.zw. The words are in `src/compose_spirv.rs` (the regeneration command is in
// its header); regenerate it by hand when this file changes.
#version 450

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

layout(set = 0, binding = 0) uniform sampler2D scene;
layout(set = 0, binding = 1) uniform sampler2D over;

layout(push_constant) uniform Push {
    vec4 scene_window;   // uv offset xy, scale xy of the base plane
    vec4 over_window;    // uv offset xy, scale xy of the overlay plane
} pc;

void main() {
    vec2 suv = pc.scene_window.xy + v_uv * pc.scene_window.zw;
    vec2 ouv = pc.over_window.xy + v_uv * pc.over_window.zw;
    vec4 s = texture(scene, suv);
    vec4 o = texture(over, ouv);
    o_color = vec4(clamp(o.rgb + s.rgb * (1.0 - clamp(o.a, 0.0, 1.0)), 0.0, 1.0), 1.0);
}
