struct FrameUniforms {
    view_proj: mat4x4<f32>,
    section_planes: array<vec4<f32>, 6>,
    light_dir_ambient: vec4<f32>,
    base_color: vec4<f32>,
    wire_color: vec4<f32>,
    render_mode: u32,
    wire_width_px: f32,
    pad0: u32,
    pad1: u32,
};

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(0) @binding(1) var<storage, read> positions: array<f32>;
@group(0) @binding(2) var<storage, read> normals: array<f32>;
@group(0) @binding(3) var<storage, read> indices: array<i32>;
@group(0) @binding(4) var<storage, read> vertex_instance: array<i32>;
@group(0) @binding(5) var<storage, read> instance_transforms: array<mat4x4<f32>>;
@group(0) @binding(6) var<storage, read> instance_states: array<i32>;

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_nrm: vec3<f32>,
    @location(2) bary: vec3<f32>,
    @location(3) @interpolate(flat) state: u32,
};

@vertex
fn vs_main(@builtin(vertex_index) vidx: u32) -> VertexOut {
    let vert_idx = u32(indices[vidx]);
    let p_off = vert_idx * 3u;

    let local_pos = vec3<f32>(
        positions[p_off],
        positions[p_off + 1u],
        positions[p_off + 2u],
    );
    let local_nrm = vec3<f32>(
        normals[p_off],
        normals[p_off + 1u],
        normals[p_off + 2u],
    );

    let inst_idx = u32(vertex_instance[vert_idx]);
    let model_mat = instance_transforms[inst_idx];
    let state = u32(instance_states[inst_idx]);

    let world_pos4 = model_mat * vec4<f32>(local_pos, 1.0);
    let clip_pos = frame.view_proj * world_pos4;

    let c0 = model_mat[0].xyz;
    let c1 = model_mat[1].xyz;
    let c2 = model_mat[2].xyz;
    let cof0 = cross(c1, c2);
    let cof1 = cross(c2, c0);
    let cof2 = cross(c0, c1);
    let det_sign = select(-1.0, 1.0, dot(c0, cof0) >= 0.0);
    let world_nrm_raw = (cof0 * local_nrm.x + cof1 * local_nrm.y + cof2 * local_nrm.z) * det_sign;
    let nrm_len = length(world_nrm_raw);
    let world_nrm = select(vec3<f32>(0.0, 0.0, 1.0), world_nrm_raw / nrm_len, nrm_len > 1e-6);

    let corner = vidx % 3u;
    var bary = vec3<f32>(0.0, 0.0, 1.0);
    if (corner == 0u) {
        bary = vec3<f32>(1.0, 0.0, 0.0);
    } else if (corner == 1u) {
        bary = vec3<f32>(0.0, 1.0, 0.0);
    }

    var out: VertexOut;
    out.clip_pos = clip_pos;
    out.world_pos = world_pos4.xyz;
    out.world_nrm = world_nrm;
    out.bary = bary;
    out.state = state;
    return out;
}

fn overlay_state_color(state: u32, base_rgb: vec3<f32>) -> vec3<f32> {
    switch state {
        case 1u: {
            return vec3<f32>(0.16, 0.76, 0.38); // Added
        }
        case 2u: {
            return vec3<f32>(0.95, 0.62, 0.14); // Modified
        }
        case 3u: {
            return vec3<f32>(0.88, 0.22, 0.22); // Deleted
        }
        case 4u: {
            return vec3<f32>(0.18, 0.58, 0.98); // Selected
        }
        case 5u: {
            return vec3<f32>(0.95, 0.14, 0.48); // FailingCheck
        }
        default: {
            return base_rgb; // Unchanged
        }
    }
}

@fragment
fn fs_main(in: VertexOut, @builtin(front_facing) is_front: bool) -> @location(0) vec4<f32> {
    let bary_fw = fwidth(in.bary);

    for (var i: u32 = 0u; i < 6u; i = i + 1u) {
        let plane = frame.section_planes[i];
        if (dot(plane.xyz, in.world_pos) + plane.w < 0.0) {
            discard;
        }
    }

    let n_len = length(in.world_nrm);
    var nrm = select(vec3<f32>(0.0, 0.0, 1.0), in.world_nrm / n_len, n_len > 1e-6);
    if (!is_front) {
        nrm = -nrm;
    }

    let l_raw = frame.light_dir_ambient.xyz;
    let l_len = length(l_raw);
    let l_dir = select(vec3<f32>(0.35, 0.55, 0.75), l_raw / l_len, l_len > 1e-6);
    let ambient = clamp(frame.light_dir_ambient.w, 0.0, 1.0);

    let ndotl = max(dot(nrm, l_dir), 0.0);
    let hemi = 0.5 + 0.5 * nrm.z;
    let diffuse_term = ambient * (0.6 + 0.4 * hemi) + (1.0 - ambient) * ndotl;

    let edge_width = max(bary_fw * max(frame.wire_width_px, 0.5), vec3<f32>(1e-5));
    let a3 = smoothstep(vec3<f32>(0.0), edge_width, in.bary);
    let edge_factor = 1.0 - min(min(a3.x, a3.y), a3.z);

    if (frame.render_mode == 2u) {
        let surface_tint = vec3<f32>(0.92, 0.93, 0.95) * (0.75 + 0.25 * hemi);
        let wire_rgb = mix(surface_tint, frame.wire_color.rgb, edge_factor);
        return vec4<f32>(wire_rgb, 1.0);
    }

    if (frame.render_mode == 3u) {
        let state_rgb = overlay_state_color(in.state, frame.base_color.rgb);
        let shaded = state_rgb * diffuse_term;
        let outlined = mix(shaded, frame.wire_color.rgb, edge_factor * 0.30);
        return vec4<f32>(outlined, 1.0);
    }

    if (frame.render_mode == 1u) {
        let half_vec = normalize(l_dir + vec3<f32>(0.0, 0.0, 1.0));
        let spec = pow(max(dot(nrm, half_vec), 0.0), 24.0) * 0.18;
        let lit = frame.base_color.rgb * diffuse_term + vec3<f32>(spec);
        let pbr_rgb = mix(lit, frame.wire_color.rgb, edge_factor * 0.15);
        return vec4<f32>(pbr_rgb, frame.base_color.a);
    }

    // Clay (0u)
    let clay_rgb = frame.base_color.rgb * diffuse_term;
    return vec4<f32>(clay_rgb, frame.base_color.a);
}
