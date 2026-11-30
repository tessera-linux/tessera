// The fullscreen triangle of the two-plane present compose pass (compose.rs).
//
// One draw covers the whole composite. The raw uv covers 0 to 2 over the triangle, of which 0 to 1 is
// on screen; the fragment shader applies each plane's uv window (push constants) to it.
#version 450

layout(location = 0) out vec2 v_uv;

void main() {
    uint id = uint(gl_VertexIndex);
    v_uv = vec2(float((id << 1) & 2), float(id & 2));
    gl_Position = vec4(v_uv * vec2(2.0, -2.0) + vec2(-1.0, 1.0), 0.0, 1.0);
}
