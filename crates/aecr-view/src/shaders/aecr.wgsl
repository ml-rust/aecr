const PI: f32 = 3.14159265359;
const ARCH_ROUGHNESS: f32 = 0.45;
const ARCH_F0: f32 = 0.04;
const GROUND_AO_HEIGHT_M: f32 = 1.5;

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
    sun_dir_intensity: vec4<f32>,
    sun_color_ao: vec4<f32>,
    sky_color_exposure: vec4<f32>,
    ground_color_pad: vec4<f32>,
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
    let raw_state = bitcast<u32>(instance_states[inst_idx]);
    let state = raw_state & 0x7FFFFFFFu;
    if ((raw_state & 0x80000000u) != 0u) {
        var hidden_out: VertexOut;
        hidden_out.clip_pos = vec4<f32>(2.0, 2.0, 2.0, 1.0);
        hidden_out.world_pos = vec3<f32>(0.0, 0.0, 0.0);
        hidden_out.world_nrm = vec3<f32>(0.0, 0.0, 1.0);
        hidden_out.bary = vec3<f32>(1.0, 0.0, 0.0);
        hidden_out.state = state;
        return hidden_out;
    }
    let model_mat = instance_transforms[inst_idx];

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
        case 6u: {
            return mix(base_rgb, vec3<f32>(0.12, 0.78, 0.68), 0.45); // BorrowedBySelf
        }
        case 7u: {
            return mix(base_rgb, vec3<f32>(0.92, 0.45, 0.32), 0.55); // BorrowedByPeer
        }
        default: {
            return base_rgb; // Unchanged
        }
    }
}

fn safe_normalize(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len = length(v);
    return select(fallback, v / len, len > 1e-6);
}

fn aces_tonemap(hdr_rgb: vec3<f32>) -> vec3<f32> {
    let v = max(hdr_rgb, vec3<f32>(0.0));
    let num = v * (2.51 * v + vec3<f32>(0.03));
    let den = v * (2.43 * v + vec3<f32>(0.59)) + vec3<f32>(0.14);
    return clamp(num / den, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn analytic_contact_ao(world_z: f32, hemi_t: f32, ao_strength: f32) -> f32 {
    let strength = clamp(ao_strength, 0.0, 1.0);
    let ground_contact = smoothstep(0.0, GROUND_AO_HEIGHT_M, max(world_z, 0.0));
    let sky_openness = clamp(0.35 + 0.65 * hemi_t, 0.0, 1.0);
    let contact_factor = mix(0.45, 1.0, ground_contact) * mix(0.65, 1.0, sky_openness);
    return mix(1.0, contact_factor, strength);
}

fn sample_pcf3x3_shadow(
    receiver_depth: f32,
    ndotl: f32,
    bias: f32,
    depth_samples: array<f32, 9>,
) -> f32 {
    let slope_bias = max(bias, 0.0) * max(1.0 - clamp(ndotl, 0.0, 1.0), 0.15);
    var lit: f32 = 0.0;
    for (var i: u32 = 0u; i < 9u; i = i + 1u) {
        if (receiver_depth - slope_bias <= depth_samples[i]) {
            lit = lit + 1.0;
        }
    }
    return lit / 9.0;
}

fn evaluate_ssao_cavity(
    world_pos: vec3<f32>,
    nrm: vec3<f32>,
    radius_m: f32,
    bias: f32,
    intensity: f32,
) -> f32 {
    let radius = max(radius_m, 1e-4);
    let hemi_t = clamp(0.5 * nrm.z + 0.5, 0.0, 1.0);
    let ground_contact = smoothstep(0.0, radius, max(world_pos.z - max(bias, 0.0), 0.0));
    let cavity = (1.0 - ground_contact) * (1.0 - 0.35 * hemi_t);
    return clamp(1.0 - cavity * clamp(intensity, 0.0, 1.0), 0.0, 1.0);
}

fn evaluate_architectural_shading(
    nrm: vec3<f32>,
    world_pos: vec3<f32>,
    base_rgb: vec3<f32>,
    include_specular: bool,
) -> vec3<f32> {
    let up = vec3<f32>(0.0, 0.0, 1.0);
    let l_dir = safe_normalize(frame.sun_dir_intensity.xyz, vec3<f32>(0.42, 0.56, 0.71));
    let h_dir = safe_normalize(l_dir + up, up);

    let hemi_t = clamp(0.5 * nrm.z + 0.5, 0.0, 1.0);
    let hemi_ibl = mix(frame.ground_color_pad.xyz, frame.sky_color_exposure.xyz, hemi_t);
    let ao = analytic_contact_ao(world_pos.z, hemi_t, frame.sun_color_ao.w);

    let ndotl = max(dot(nrm, l_dir), 0.0);
    let sun_rad = max(frame.sun_color_ao.xyz, vec3<f32>(0.0)) * max(frame.sun_dir_intensity.w, 0.0);

    var spec = vec3<f32>(0.0);
    if (include_specular) {
        let ndoth = max(dot(nrm, h_dir), 0.0);
        let vdoth = max(dot(up, h_dir), 0.0);
        let alpha = ARCH_ROUGHNESS * ARCH_ROUGHNESS;
        let alpha2 = alpha * alpha;
        let denom = ndoth * ndoth * (alpha2 - 1.0) + 1.0;
        let d_ggx = alpha2 / max(PI * denom * denom, 1e-6);
        let one_minus_vdoth = clamp(1.0 - vdoth, 0.0, 1.0);
        let one_minus_vdoth2 = one_minus_vdoth * one_minus_vdoth;
        let f_schlick = ARCH_F0
            + (1.0 - ARCH_F0) * (one_minus_vdoth2 * one_minus_vdoth2 * one_minus_vdoth);
        let spec_weight = d_ggx * f_schlick * 0.25 * ndotl;
        spec = sun_rad * spec_weight;
    }

    let exposure = max(frame.sky_color_exposure.w, 0.0);
    let hdr = (max(base_rgb, vec3<f32>(0.0))
        * (max(hemi_ibl, vec3<f32>(0.0)) * ao + sun_rad * ndotl)
        + spec)
        * exposure;
    return aces_tonemap(hdr);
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

    var nrm = safe_normalize(in.world_nrm, vec3<f32>(0.0, 0.0, 1.0));
    if (!is_front) {
        nrm = -nrm;
    }

    let hemi_t = clamp(0.5 * nrm.z + 0.5, 0.0, 1.0);

    let edge_width = max(bary_fw * max(frame.wire_width_px, 0.5), vec3<f32>(1e-5));
    let a3 = smoothstep(vec3<f32>(0.0), edge_width, in.bary);
    let edge_factor = 1.0 - min(min(a3.x, a3.y), a3.z);

    if (frame.render_mode == 2u) {
        let surface_tint = vec3<f32>(0.92, 0.93, 0.95) * (0.75 + 0.25 * hemi_t);
        let wire_rgb = mix(surface_tint, frame.wire_color.rgb, edge_factor);
        return vec4<f32>(wire_rgb, 1.0);
    }

    if (frame.render_mode == 3u) {
        let state_rgb = overlay_state_color(in.state, frame.base_color.rgb);
        let shaded = evaluate_architectural_shading(nrm, in.world_pos, state_rgb, false);
        let outlined = mix(shaded, frame.wire_color.rgb, edge_factor * 0.30);
        return vec4<f32>(outlined, 1.0);
    }

    if (frame.render_mode == 1u) {
        let lit = evaluate_architectural_shading(nrm, in.world_pos, frame.base_color.rgb, true);
        let pbr_rgb = mix(lit, frame.wire_color.rgb, edge_factor * 0.15);
        return vec4<f32>(pbr_rgb, frame.base_color.a);
    }

    // Clay (0u)
    let clay_rgb = evaluate_architectural_shading(nrm, in.world_pos, frame.base_color.rgb, false);
    return vec4<f32>(clay_rgb, frame.base_color.a);
}
