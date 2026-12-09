//! ISO 3382-1/2 octave-band room acoustics and IEC 60268-16 Speech Transmission Index (STI)
//! verification (`mepr::acoustics`) over [`PigSnapshot`] graphs.

use std::collections::BTreeSet;

use mepr::acoustics::{RoomAcousticsInput, analyze_room_acoustics};

use crate::error::PigError;
use crate::graph::PigSnapshot;
use crate::ids::NodeId;
use crate::physics::schema::{
    AcousticSurfaceSpec, PigPhysicsSpec, collect_anchor_target_ids, parse_physics_spec,
};
use crate::verify::{Diagnostic, DiagnosticSeverity};

/// Quantitative summary produced by an ISO 3382 room acoustics Tier 2 verification pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MepAcousticsSummary {
    /// Number of acoustic rooms evaluated.
    pub rooms_checked: usize,
    /// Maximum mid-frequency reverberation time (`RT60`, mean of 500 and 1000 Hz Eyring) in seconds.
    pub max_mid_freq_rt60_s: f64,
    /// Minimum IEC 60268-16 Speech Transmission Index (`STI`) across evaluated rooms (`0.0..=1.0`).
    pub min_sti: f64,
    /// Maximum Sabine 500 Hz reverberation time across evaluated rooms in seconds.
    pub max_sabine_rt60_500hz_s: f64,
    /// Maximum Fitzroy 500 Hz reverberation time across evaluated rooms in seconds.
    pub max_fitzroy_rt60_500hz_s: f64,
}

/// Complete output of [`verify_mep_acoustics`].
#[derive(Debug, Clone, PartialEq)]
pub struct MepAcousticsReport {
    /// `true` when the snapshot contains at least one [`PigPhysicsSpec::MepAcousticRoom`] node.
    pub active: bool,
    /// Sorted PIG [`NodeId`]s watched by [`crate::verify::CheckKind::MepAcoustics`].
    pub watched_nodes: Vec<NodeId>,
    /// Diagnostics emitted during ISO 3382 `RT60` and IEC 60268-16 `STI` checks.
    pub diagnostics: Vec<Diagnostic>,
    /// Quantitative summary when at least one acoustic room evaluated cleanly.
    pub summary: Option<MepAcousticsSummary>,
}

struct ParsedAcousticRoom {
    pig_id: NodeId,
    name: String,
    volume_m3: f64,
    surfaces: Vec<AcousticSurfaceSpec>,
    air_absorption_m: [f64; 6],
    background_noise_db: [f64; 6],
    source_power_db: [f64; 6],
    listener_distance_m: f64,
    max_rt60_s: Option<f64>,
    min_sti: Option<f64>,
}

/// Evaluates ISO 3382-1/2 room reverberation times (`Sabine`, `Eyring`, `Fitzroy`) and IEC 60268-16
/// Speech Transmission Index (`STI`) across all [`PigPhysicsSpec::MepAcousticRoom`] nodes.
pub fn verify_mep_acoustics(snapshot: &PigSnapshot) -> Result<MepAcousticsReport, PigError> {
    let mut watched_nodes = BTreeSet::new();
    let mut rooms: Vec<ParsedAcousticRoom> = Vec::new();

    for (&id, node) in &snapshot.nodes {
        let Some(spec) = parse_physics_spec(node)? else {
            continue;
        };
        if let PigPhysicsSpec::MepAcousticRoom {
            volume_m3,
            surfaces,
            air_absorption_m,
            background_noise_db,
            source_power_db,
            listener_distance_m,
            max_rt60_s,
            min_sti,
        } = spec
        {
            collect_anchor_target_ids(node, &mut watched_nodes);
            rooms.push(ParsedAcousticRoom {
                pig_id: id,
                name: node.name.clone(),
                volume_m3,
                surfaces,
                air_absorption_m,
                background_noise_db,
                source_power_db,
                listener_distance_m,
                max_rt60_s,
                min_sti,
            });
        }
    }

    if rooms.is_empty() {
        return Ok(MepAcousticsReport {
            active: false,
            watched_nodes: Vec::new(),
            diagnostics: Vec::new(),
            summary: None,
        });
    }

    let mut diagnostics = Vec::new();
    let mut max_mid_freq_rt60_s = 0.0_f64;
    let mut min_sti = f64::INFINITY;
    let mut max_sabine_rt60_500hz_s = 0.0_f64;
    let mut max_fitzroy_rt60_500hz_s = 0.0_f64;

    for room in &rooms {
        let input = RoomAcousticsInput {
            volume_m3: room.volume_m3,
            surfaces: room
                .surfaces
                .iter()
                .map(AcousticSurfaceSpec::to_mepr)
                .collect(),
            air_absorption_m: room.air_absorption_m,
            background_noise_db: room.background_noise_db,
            source_power_db: room.source_power_db,
            listener_distance_m: room.listener_distance_m,
        };
        let res = analyze_room_acoustics(&input)?;

        max_mid_freq_rt60_s = max_mid_freq_rt60_s.max(res.mid_freq_rt60_s);
        min_sti = min_sti.min(res.sti);
        max_sabine_rt60_500hz_s = max_sabine_rt60_500hz_s.max(res.bands[2].sabine_rt60_s);
        max_fitzroy_rt60_500hz_s = max_fitzroy_rt60_500hz_s.max(res.bands[2].fitzroy_rt60_s);

        if let Some(limit_rt60) = room.max_rt60_s
            && res.mid_freq_rt60_s > limit_rt60
        {
            diagnostics.push(Diagnostic {
                node: Some(room.pig_id),
                code: "MEPR_ACOUSTICS_RT60_EXCEEDED".to_owned(),
                message: format!(
                    "acoustic room '{}' mid-frequency RT60 {:.3} s exceeds limit {:.3} s",
                    room.name, res.mid_freq_rt60_s, limit_rt60
                ),
                severity: DiagnosticSeverity::Error,
            });
        }

        if let Some(limit_sti) = room.min_sti
            && res.sti < limit_sti
        {
            diagnostics.push(Diagnostic {
                node: Some(room.pig_id),
                code: "MEPR_ACOUSTICS_STI_LOW".to_owned(),
                message: format!(
                    "acoustic room '{}' STI {:.3} ({:?}) is below minimum {:.3}",
                    room.name, res.sti, res.speech_rating, limit_sti
                ),
                severity: DiagnosticSeverity::Error,
            });
        }
    }

    Ok(MepAcousticsReport {
        active: true,
        watched_nodes: watched_nodes.into_iter().collect(),
        diagnostics,
        summary: Some(MepAcousticsSummary {
            rooms_checked: rooms.len(),
            max_mid_freq_rt60_s,
            min_sti,
            max_sabine_rt60_500hz_s,
            max_fitzroy_rt60_500hz_s,
        }),
    })
}
