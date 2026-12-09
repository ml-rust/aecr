//! Parametric architectural primitives: walls, openings, slabs, stairs, and roofs on
//! `cadr::brep`, `aecr-pig`, `aecr-codes`, and `aecr-cost`.

#![forbid(unsafe_code)]

pub mod curtain_wall;
pub mod electrical;
pub mod error;
pub mod framing;
pub mod gable_wall;
pub mod geom;
pub mod opening;
pub mod roof;
pub mod slab;
pub mod stair;
pub mod wall;
pub mod wall_join;

pub use curtain_wall::{
    CurtainGridSpacing, CurtainPanelKind, CurtainWallSpec, CurtainWallTakeoff, MullionProfile,
    build_curtain_wall_breps, curtain_wall_takeoff,
};
pub use electrical::{
    ElectricalDeviceKind, PlacedElectricalDevice, RoomLightingLayoutSpec, SwitchGroupLink,
    WallDeviceLayoutSpec, emit_electrical_device_commands, link_switch_to_luminaires,
    place_devices_along_wall, plan_luminaire_grid,
};
pub use error::ArchError;
pub use framing::{
    FloorFramingRule, FramingAssembly, FramingCutLine, FramingCutList, FramingMaterial,
    FramingMember, FramingMemberRole, FramingProfile, RoofPurlinRule, WallFramingRule,
    build_framing_breps, generate_floor_framing, generate_roof_purlins, generate_wall_framing,
};
pub use gable_wall::GableWallSpec;
pub use geom::{make_planar_polyhedron, make_prism_at, subtract_cutters};
pub use opening::{DoorSwing, OpeningKind, OpeningSpec, SkylightSpec};
pub use roof::{DormerKind, DormerRoofSpec, DormerSpec, RoofEdge, RoofProfile, RoofSpec};
pub use slab::{BuiltSlab, SlabSpec, SlabVoid};
pub use stair::{StairFlight, StairLanding, StairSpec, WinderStairSpec, WinderTurnKind};
pub use wall::{BuiltWall, LayerFunction, WallAssembly, WallLayer, WallSpec};
pub use wall_join::{
    ArcWallSpec, LayerJoinTrim, LayerPriority, RevealWrapSpec, SlantedWallSpec, WallJoinKind,
    arc_wall_area_and_volume, build_arc_wall_brep, build_slanted_wall_brep, resolve_wall_join,
};
