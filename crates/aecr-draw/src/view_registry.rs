//! Architectural view registry, view templates, view range classification, graphic filters,
//! underlays, and area plan compilation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::paper::DrawingScale;
use crate::scope_box::ScopeBox;
use crate::sheet::{DrawingSheet, SheetViewport};

/// Semantic architectural view type registered in [`ViewRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ViewKind {
    /// Horizontal floor plan cut looking downward.
    FloorPlan,
    /// Horizontal reflected ceiling plan cut looking upward.
    ReflectedCeilingPlan,
    /// Vertical building section cut.
    Section,
    /// Orthographic exterior or interior elevation.
    Elevation,
    /// Enlarged detail callout view.
    Callout,
    /// Spatial gross/net area analysis plan.
    AreaPlan,
    /// Three-dimensional isometric or axonometric detail view.
    Detail3D,
}

/// Engineering or architectural discipline controlling view presentation defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ViewDiscipline {
    /// Architectural building envelope and interior layout.
    Architecture,
    /// Primary and secondary structural framing.
    Structure,
    /// HVAC and mechanical systems.
    Mechanical,
    /// Power, lighting, and low-voltage electrical systems.
    Electrical,
    /// Domestic water, drainage, and fire protection plumbing.
    Plumbing,
    /// Multi-discipline coordination overlay.
    Coordination,
}

/// Vertical elevation band returned by [`ViewRange::classify_elevation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ViewRangeBand {
    /// Entire element lies strictly above `top_m`.
    AboveTop,
    /// Element lies above `cut_plane_m` and extends at or below `top_m`.
    Overhead,
    /// Element intersects `cut_plane_m`.
    Cut,
    /// Element lies below `cut_plane_m` and extends at or above `bottom_m`.
    BelowCut,
    /// Element lies below `bottom_m` and extends at or above `view_depth_m`.
    ViewDepth,
    /// Entire element lies strictly below `view_depth_m`.
    BelowRange,
}

/// Horizontal plan view range elevations in meters (`top_m >= cut_plane_m >= bottom_m >= view_depth_m`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewRange {
    /// Upper clip elevation in meters.
    pub top_m: f64,
    /// Primary horizontal section cut plane elevation in meters.
    pub cut_plane_m: f64,
    /// Primary view bottom elevation in meters.
    pub bottom_m: f64,
    /// Extended view depth elevation below `bottom_m` in meters.
    pub view_depth_m: f64,
    /// When `true`, elements in [`ViewRangeBand::Overhead`] render as dashed overhead lines.
    pub overhead_dashed: bool,
}

impl ViewRange {
    /// Checks that all elevations are finite and satisfy `top_m >= cut_plane_m >= bottom_m >= view_depth_m`.
    pub fn validate(&self) -> Result<(), DrawError> {
        if !self.top_m.is_finite()
            || !self.cut_plane_m.is_finite()
            || !self.bottom_m.is_finite()
            || !self.view_depth_m.is_finite()
        {
            return Err(DrawError::InvalidSheet(
                "view range elevations must be finite".to_owned(),
            ));
        }
        if self.top_m < self.cut_plane_m {
            return Err(DrawError::InvalidSheet(format!(
                "view range top_m ({}) must be >= cut_plane_m ({})",
                self.top_m, self.cut_plane_m
            )));
        }
        if self.cut_plane_m < self.bottom_m {
            return Err(DrawError::InvalidSheet(format!(
                "view range cut_plane_m ({}) must be >= bottom_m ({})",
                self.cut_plane_m, self.bottom_m
            )));
        }
        if self.bottom_m < self.view_depth_m {
            return Err(DrawError::InvalidSheet(format!(
                "view range bottom_m ({}) must be >= view_depth_m ({})",
                self.bottom_m, self.view_depth_m
            )));
        }
        Ok(())
    }

    /// Classifies an element vertical interval `[z_min, z_max]` into a [`ViewRangeBand`].
    #[must_use]
    pub fn classify_elevation(&self, z_min: f64, z_max: f64) -> ViewRangeBand {
        if !z_min.is_finite() || !z_max.is_finite() {
            return ViewRangeBand::BelowRange;
        }
        let (lo, hi) = if z_min <= z_max {
            (z_min, z_max)
        } else {
            (z_max, z_min)
        };
        if lo > self.top_m {
            ViewRangeBand::AboveTop
        } else if hi < self.view_depth_m {
            ViewRangeBand::BelowRange
        } else if lo <= self.cut_plane_m && hi >= self.cut_plane_m {
            ViewRangeBand::Cut
        } else if lo > self.cut_plane_m {
            ViewRangeBand::Overhead
        } else if hi >= self.bottom_m {
            ViewRangeBand::BelowCut
        } else {
            ViewRangeBand::ViewDepth
        }
    }
}

/// Reference underlay elevation band displayed behind a plan view.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct UnderlaySpec {
    /// Lower underlay level elevation in meters.
    pub base_level_z_m: f64,
    /// Upper underlay level elevation in meters.
    pub top_level_z_m: f64,
    /// When `true`, underlay looks upward (reflected); when `false`, looks downward.
    pub look_up: bool,
    /// When `true`, underlay geometry renders in halftone.
    pub halftone: bool,
}

impl UnderlaySpec {
    /// Checks that underlay elevations are finite and `top_level_z_m >= base_level_z_m`.
    pub fn validate(&self) -> Result<(), DrawError> {
        if !self.base_level_z_m.is_finite() || !self.top_level_z_m.is_finite() {
            return Err(DrawError::InvalidSheet(
                "underlay elevations must be finite".to_owned(),
            ));
        }
        if self.top_level_z_m < self.base_level_z_m {
            return Err(DrawError::InvalidSheet(format!(
                "underlay top_level_z_m ({}) must be >= base_level_z_m ({})",
                self.top_level_z_m, self.base_level_z_m
            )));
        }
        Ok(())
    }

    /// Returns `true` when `[z_min, z_max]` overlaps `[base_level_z_m, top_level_z_m]`.
    #[must_use]
    pub fn overlaps(&self, z_min: f64, z_max: f64) -> bool {
        if !z_min.is_finite() || !z_max.is_finite() {
            return false;
        }
        let (lo, hi) = if z_min <= z_max {
            (z_min, z_max)
        } else {
            (z_max, z_min)
        };
        lo <= self.top_level_z_m && hi >= self.base_level_z_m
    }
}

/// Parameter-driven visibility and graphic override rule evaluated on elements in a view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewFilterRule {
    /// Human-readable rule name.
    pub name: String,
    /// Target element category (`"*"` or empty matches all categories; case-insensitive).
    pub category_match: String,
    /// Element parameter key tested by this rule.
    pub param_key: String,
    /// Exact parameter value required for this rule to match.
    pub equals_value: String,
    /// Visibility override (`false` hides matching elements).
    pub visible: bool,
    /// Halftone graphic override applied when `true`.
    pub halftone: bool,
    /// Optional hex color override (for example, `"#FF0000"`).
    pub override_hex: Option<String>,
}

impl ViewFilterRule {
    /// Returns `true` when `category` and `params` match this rule.
    #[must_use]
    pub fn matches(&self, category: &str, params: &BTreeMap<String, String>) -> bool {
        let cat_ok = self.category_match.is_empty()
            || self.category_match == "*"
            || self.category_match.eq_ignore_ascii_case(category);
        if !cat_ok {
            return false;
        }
        params
            .get(&self.param_key)
            .is_some_and(|val| val == &self.equals_value)
    }
}

/// Reusable view template applied across multiple [`ViewSpec`] entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewTemplate {
    /// Unique template name.
    pub name: String,
    /// View discipline enforced by this template.
    pub discipline: ViewDiscipline,
    /// Metric drawing scale enforced by this template.
    pub scale: DrawingScale,
    /// Optional view range enforced by this template.
    pub view_range: Option<ViewRange>,
    /// Ordered graphic filter rules enforced by this template.
    pub filters: Vec<ViewFilterRule>,
}

/// Configured architectural drawing view stored in [`ViewRegistry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewSpec {
    /// Unique view identifier.
    pub view_id: String,
    /// Human-readable view title.
    pub name: String,
    /// Semantic view type.
    pub kind: ViewKind,
    /// Assigned discipline.
    pub discipline: ViewDiscipline,
    /// Metric drawing scale.
    pub scale: DrawingScale,
    /// Optional horizontal view range.
    pub view_range: Option<ViewRange>,
    /// Optional reference underlay specification.
    pub underlay: Option<UnderlaySpec>,
    /// Ordered parameter-based visibility and graphic override rules.
    pub filters: Vec<ViewFilterRule>,
    /// Optional name of the [`ViewTemplate`] bound to this view.
    pub template_name: Option<String>,
    /// Optional [`ScopeBox::id`] synchronizing this view's 3D crop extents.
    #[serde(default)]
    pub scope_box_id: Option<String>,
}

/// Resolved element visibility and graphic presentation in a specific view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementGraphicsOverride {
    /// Whether the element is visible in the evaluated view.
    pub visible: bool,
    /// Whether the element renders in halftone.
    pub halftone: bool,
    /// Whether the element renders with dashed overhead linework.
    pub dashed: bool,
    /// Optional hex color override resolved from matching filters.
    pub override_hex: Option<String>,
    /// Resolved [`ViewRangeBand`] when both a view range and element elevation bounds exist.
    pub range_band: Option<ViewRangeBand>,
}

/// Registry managing reusable [`ViewTemplate`]s, [`ScopeBox`]es, and live [`ViewSpec`] definitions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewRegistry {
    templates: BTreeMap<String, ViewTemplate>,
    views: BTreeMap<String, ViewSpec>,
    #[serde(default)]
    scope_boxes: BTreeMap<String, ScopeBox>,
}

impl ViewRegistry {
    /// Creates an empty [`ViewRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or replaces a [`ViewTemplate`] after checking its name and optional [`ViewRange`].
    pub fn register_template(&mut self, template: ViewTemplate) -> Result<(), DrawError> {
        if template.name.trim().is_empty() {
            return Err(DrawError::InvalidSheet(
                "view template name must not be empty".to_owned(),
            ));
        }
        if let Some(range) = template.view_range {
            range.validate()?;
        }
        self.templates.insert(template.name.clone(), template);
        Ok(())
    }

    /// Returns a registered [`ViewTemplate`] by name.
    #[must_use]
    pub fn get_template(&self, name: &str) -> Option<&ViewTemplate> {
        self.templates.get(name)
    }

    /// Returns all registered templates ordered by name.
    #[must_use]
    pub fn templates(&self) -> &BTreeMap<String, ViewTemplate> {
        &self.templates
    }

    /// Creates and stores a [`ViewSpec`], applying `template_name` immediately when present.
    pub fn create_view(&mut self, mut spec: ViewSpec) -> Result<(), DrawError> {
        if spec.view_id.trim().is_empty() {
            return Err(DrawError::InvalidSheet(
                "view_id must not be empty".to_owned(),
            ));
        }
        if self.views.contains_key(&spec.view_id) {
            return Err(DrawError::InvalidSheet(format!(
                "duplicate view_id '{}'",
                spec.view_id
            )));
        }
        if let Some(range) = spec.view_range {
            range.validate()?;
        }
        if let Some(underlay) = spec.underlay {
            underlay.validate()?;
        }
        if let Some(ref sb_id) = spec.scope_box_id
            && !self.scope_boxes.contains_key(sb_id)
        {
            return Err(DrawError::InvalidSheet(format!(
                "unknown scope box '{sb_id}'"
            )));
        }
        if let Some(ref tpl_name) = spec.template_name {
            let tpl = self.templates.get(tpl_name).ok_or_else(|| {
                DrawError::InvalidSheet(format!("unknown view template '{tpl_name}'"))
            })?;
            spec.discipline = tpl.discipline;
            spec.scale = tpl.scale;
            spec.view_range = tpl.view_range;
            spec.filters = tpl.filters.clone();
        }
        self.views.insert(spec.view_id.clone(), spec);
        Ok(())
    }

    /// Returns a view by `view_id`.
    #[must_use]
    pub fn get_view(&self, view_id: &str) -> Option<&ViewSpec> {
        self.views.get(view_id)
    }

    /// Returns a mutable reference to a view by `view_id`.
    #[must_use]
    pub fn get_view_mut(&mut self, view_id: &str) -> Option<&mut ViewSpec> {
        self.views.get_mut(view_id)
    }

    /// Returns all registered views ordered by `view_id`.
    #[must_use]
    pub fn views(&self) -> &BTreeMap<String, ViewSpec> {
        &self.views
    }

    /// Applies an existing [`ViewTemplate`] to an existing view.
    pub fn apply_template(&mut self, view_id: &str, template_name: &str) -> Result<(), DrawError> {
        let tpl = self.templates.get(template_name).ok_or_else(|| {
            DrawError::InvalidSheet(format!("unknown view template '{template_name}'"))
        })?;
        let view = self
            .views
            .get_mut(view_id)
            .ok_or_else(|| DrawError::InvalidSheet(format!("unknown view '{view_id}'")))?;
        view.discipline = tpl.discipline;
        view.scale = tpl.scale;
        view.view_range = tpl.view_range;
        view.filters.clone_from(&tpl.filters);
        view.template_name = Some(tpl.name.clone());
        Ok(())
    }

    /// Evaluates view range clipping, underlay fallback, and graphic filter rules for an element.
    pub fn evaluate_element_visibility(
        &self,
        view_id: &str,
        category: &str,
        params: &BTreeMap<String, String>,
        z_bounds: Option<(f64, f64)>,
    ) -> Result<ElementGraphicsOverride, DrawError> {
        let view = self
            .views
            .get(view_id)
            .ok_or_else(|| DrawError::InvalidSheet(format!("unknown view '{view_id}'")))?;

        let mut visible = true;
        let mut halftone = false;
        let mut dashed = false;
        let mut override_hex: Option<String> = None;
        let mut range_band = None;

        if let (Some(range), Some((z_min, z_max))) = (view.view_range, z_bounds) {
            range.validate()?;
            let band = range.classify_elevation(z_min, z_max);
            range_band = Some(band);
            match band {
                ViewRangeBand::AboveTop | ViewRangeBand::BelowRange => {
                    if let Some(underlay) = view.underlay
                        && underlay.overlaps(z_min, z_max)
                    {
                        visible = true;
                        halftone = underlay.halftone;
                    } else {
                        visible = false;
                    }
                }
                ViewRangeBand::Overhead => {
                    visible = range.overhead_dashed;
                    dashed = range.overhead_dashed;
                }
                ViewRangeBand::Cut | ViewRangeBand::BelowCut | ViewRangeBand::ViewDepth => {
                    visible = true;
                }
            }
        }

        for rule in &view.filters {
            if rule.matches(category, params) {
                if !rule.visible {
                    visible = false;
                }
                if rule.halftone {
                    halftone = true;
                }
                if let Some(ref hex) = rule.override_hex {
                    override_hex = Some(hex.clone());
                }
            }
        }

        Ok(ElementGraphicsOverride {
            visible,
            halftone,
            dashed,
            override_hex,
            range_band,
        })
    }

    /// Registers or replaces a [`ScopeBox`] after validating its 3D extents and rotation.
    pub fn register_scope_box(&mut self, scope_box: ScopeBox) -> Result<(), DrawError> {
        scope_box.validate()?;
        self.scope_boxes.insert(scope_box.id.clone(), scope_box);
        Ok(())
    }

    /// Updates an existing [`ScopeBox`] in place so all assigned views share the revised crop volume.
    pub fn update_scope_box(&mut self, scope_box: ScopeBox) -> Result<(), DrawError> {
        scope_box.validate()?;
        if !self.scope_boxes.contains_key(&scope_box.id) {
            return Err(DrawError::InvalidSheet(format!(
                "unknown scope box '{}'",
                scope_box.id
            )));
        }
        self.scope_boxes.insert(scope_box.id.clone(), scope_box);
        Ok(())
    }

    /// Returns a registered [`ScopeBox`] by identifier.
    #[must_use]
    pub fn get_scope_box(&self, id: &str) -> Option<&ScopeBox> {
        self.scope_boxes.get(id)
    }

    /// Returns all registered scope boxes ordered by identifier.
    #[must_use]
    pub fn scope_boxes(&self) -> &BTreeMap<String, ScopeBox> {
        &self.scope_boxes
    }

    /// Assigns (or clears when `None`) a registered [`ScopeBox`] on an existing view.
    pub fn assign_scope_box(
        &mut self,
        view_id: &str,
        scope_box_id: Option<&str>,
    ) -> Result<(), DrawError> {
        if let Some(sb_id) = scope_box_id
            && !self.scope_boxes.contains_key(sb_id)
        {
            return Err(DrawError::InvalidSheet(format!(
                "unknown scope box '{sb_id}'"
            )));
        }
        let view = self
            .views
            .get_mut(view_id)
            .ok_or_else(|| DrawError::InvalidSheet(format!("unknown view '{view_id}'")))?;
        view.scope_box_id = scope_box_id.map(str::to_owned);
        Ok(())
    }

    /// Returns all views currently bound to `scope_box_id` in deterministic `view_id` order.
    #[must_use]
    pub fn views_using_scope_box(&self, scope_box_id: &str) -> Vec<&ViewSpec> {
        self.views
            .values()
            .filter(|v| v.scope_box_id.as_deref() == Some(scope_box_id))
            .collect()
    }

    /// Synchronizes `viewport.scope_box` from the [`ScopeBox`] assigned to `view_id`.
    pub fn sync_viewport_scope_box(
        &self,
        view_id: &str,
        viewport: &mut SheetViewport,
    ) -> Result<(), DrawError> {
        let view = self
            .views
            .get(view_id)
            .ok_or_else(|| DrawError::InvalidSheet(format!("unknown view '{view_id}'")))?;
        viewport.scope_box = match &view.scope_box_id {
            Some(sb_id) => Some(
                self.scope_boxes
                    .get(sb_id)
                    .ok_or_else(|| {
                        DrawError::InvalidSheet(format!(
                            "view '{view_id}' references unknown scope box '{sb_id}'"
                        ))
                    })?
                    .clone(),
            ),
            None => None,
        };
        Ok(())
    }

    /// Synchronizes all viewports on `sheet` whose `id` maps to a registered view in `viewport_to_view`.
    ///
    /// Returns the number of viewports updated.
    pub fn sync_sheet_scope_boxes(
        &self,
        sheet: &mut DrawingSheet,
        viewport_to_view: &BTreeMap<String, String>,
    ) -> Result<usize, DrawError> {
        let mut synced = 0_usize;
        for vp in &mut sheet.viewports {
            if let Some(view_id) = viewport_to_view.get(&vp.id) {
                self.sync_viewport_scope_box(view_id, vp)?;
                synced += 1;
            }
        }
        Ok(synced)
    }

    /// Synchronizes every viewport on `sheet` whose `vp.id` matches a registered `ViewSpec::view_id`.
    ///
    /// Returns the number of viewports updated.
    pub fn sync_sheet_scope_boxes_by_id(
        &self,
        sheet: &mut DrawingSheet,
    ) -> Result<usize, DrawError> {
        let mut synced = 0_usize;
        for vp in &mut sheet.viewports {
            if self.views.contains_key(&vp.id) {
                let vp_id = vp.id.clone();
                self.sync_viewport_scope_box(&vp_id, vp)?;
                synced += 1;
            }
        }
        Ok(synced)
    }
}

/// Functional space classification used for area plan reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AreaZoneKind {
    /// Net lettable or usable floor area.
    NetFloor,
    /// Corridors, lobbies, and horizontal circulation.
    Circulation,
    /// Vertical cores, shafts, stairs, and plant rooms.
    Core,
    /// Exterior balconies and covered terraces.
    Balcony,
}

/// Named floor area zone included in an area plan calculation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AreaZone {
    /// Zone or room name.
    pub name: String,
    /// Functional area category.
    pub category: AreaZoneKind,
    /// Measured zone area in square meters.
    pub area_m2: f64,
}

/// Compiled gross/net area efficiency and plot ratio report.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AreaPlanReport {
    /// Total gross floor area across all zones in square meters.
    pub gross_floor_area_m2: f64,
    /// Total net usable floor area (`AreaZoneKind::NetFloor`) in square meters.
    pub net_floor_area_m2: f64,
    /// Total circulation area (`AreaZoneKind::Circulation`) in square meters.
    pub circulation_m2: f64,
    /// Net-to-gross efficiency ratio (`net_floor_area_m2 / gross_floor_area_m2`, `0.0` when GFA is zero).
    pub efficiency_ratio: f64,
    /// Optional floor-area / plot ratio (`gross_floor_area_m2 / site_area_m2`).
    pub plot_ratio: Option<f64>,
}

/// Compiles gross floor area, net floor area, circulation, efficiency ratio, and optional plot ratio.
pub fn compile_area_plan(
    zones: &[AreaZone],
    site_area_m2: Option<f64>,
) -> Result<AreaPlanReport, DrawError> {
    if let Some(site) = site_area_m2
        && (!site.is_finite() || site <= 0.0)
    {
        return Err(DrawError::InvalidSheet(format!(
            "site_area_m2 must be finite and > 0, got {site}"
        )));
    }

    let mut gross_floor_area_m2 = 0.0_f64;
    let mut net_floor_area_m2 = 0.0_f64;
    let mut circulation_m2 = 0.0_f64;

    for zone in zones {
        if !zone.area_m2.is_finite() || zone.area_m2 < 0.0 {
            return Err(DrawError::InvalidSheet(format!(
                "area zone '{}' has invalid area_m2 {}",
                zone.name, zone.area_m2
            )));
        }
        gross_floor_area_m2 += zone.area_m2;
        match zone.category {
            AreaZoneKind::NetFloor => net_floor_area_m2 += zone.area_m2,
            AreaZoneKind::Circulation => circulation_m2 += zone.area_m2,
            AreaZoneKind::Core | AreaZoneKind::Balcony => {}
        }
    }

    let efficiency_ratio = if gross_floor_area_m2 > 0.0 {
        net_floor_area_m2 / gross_floor_area_m2
    } else {
        0.0
    };
    let plot_ratio = site_area_m2.map(|site| gross_floor_area_m2 / site);

    Ok(AreaPlanReport {
        gross_floor_area_m2,
        net_floor_area_m2,
        circulation_m2,
        efficiency_ratio,
        plot_ratio,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        AreaZone, AreaZoneKind, UnderlaySpec, ViewDiscipline, ViewFilterRule, ViewKind, ViewRange,
        ViewRangeBand, ViewRegistry, ViewSpec, ViewTemplate, compile_area_plan,
    };
    use crate::error::DrawError;
    use crate::paper::DrawingScale;

    #[test]
    fn view_range_validation_and_band_classification() -> Result<(), DrawError> {
        let range = ViewRange {
            top_m: 3.0,
            cut_plane_m: 1.2,
            bottom_m: 0.0,
            view_depth_m: -0.5,
            overhead_dashed: true,
        };
        range.validate()?;

        assert_eq!(range.classify_elevation(3.1, 4.0), ViewRangeBand::AboveTop);
        assert_eq!(range.classify_elevation(1.5, 2.8), ViewRangeBand::Overhead);
        assert_eq!(range.classify_elevation(0.0, 2.4), ViewRangeBand::Cut);
        assert_eq!(range.classify_elevation(0.2, 0.9), ViewRangeBand::BelowCut);
        assert_eq!(
            range.classify_elevation(-0.4, -0.1),
            ViewRangeBand::ViewDepth
        );
        assert_eq!(
            range.classify_elevation(-2.0, -0.6),
            ViewRangeBand::BelowRange
        );

        let bad = ViewRange {
            top_m: 1.0,
            cut_plane_m: 1.5,
            bottom_m: 0.0,
            view_depth_m: -0.5,
            overhead_dashed: false,
        };
        assert!(bad.validate().is_err());

        let nan_range = ViewRange {
            top_m: f64::NAN,
            cut_plane_m: 1.2,
            bottom_m: 0.0,
            view_depth_m: -0.5,
            overhead_dashed: false,
        };
        assert!(nan_range.validate().is_err());
        Ok(())
    }

    #[test]
    fn registry_template_application_and_filter_evaluation() -> Result<(), DrawError> {
        let mut reg = ViewRegistry::new();
        let range = ViewRange {
            top_m: 3.0,
            cut_plane_m: 1.2,
            bottom_m: 0.0,
            view_depth_m: -0.5,
            overhead_dashed: true,
        };
        let fire_rule = ViewFilterRule {
            name: "Fire-Rated Walls".to_owned(),
            category_match: "Wall".to_owned(),
            param_key: "fire_rating".to_owned(),
            equals_value: "2HR".to_owned(),
            visible: true,
            halftone: false,
            override_hex: Some("#CC0000".to_owned()),
        };
        let hide_temp = ViewFilterRule {
            name: "Hide Temporary".to_owned(),
            category_match: "*".to_owned(),
            param_key: "phase".to_owned(),
            equals_value: "Temporary".to_owned(),
            visible: false,
            halftone: false,
            override_hex: None,
        };
        reg.register_template(ViewTemplate {
            name: "Arch Floor Plan".to_owned(),
            discipline: ViewDiscipline::Architecture,
            scale: DrawingScale::scale_1_100(),
            view_range: Some(range),
            filters: vec![fire_rule, hide_temp],
        })?;

        reg.create_view(ViewSpec {
            view_id: "L01-PLAN".to_owned(),
            name: "Level 01 Floor Plan".to_owned(),
            kind: ViewKind::FloorPlan,
            discipline: ViewDiscipline::Coordination,
            scale: DrawingScale::scale_1_200(),
            view_range: None,
            underlay: Some(UnderlaySpec {
                base_level_z_m: -3.5,
                top_level_z_m: -1.0,
                look_up: false,
                halftone: true,
            }),
            filters: vec![],
            template_name: None,
            scope_box_id: None,
        })?;

        reg.apply_template("L01-PLAN", "Arch Floor Plan")?;
        let view = reg
            .get_view("L01-PLAN")
            .ok_or_else(|| DrawError::InvalidSheet("missing view".to_owned()))?;
        assert_eq!(view.discipline, ViewDiscipline::Architecture);
        assert_eq!(view.scale, DrawingScale::scale_1_100());
        assert_eq!(view.template_name.as_deref(), Some("Arch Floor Plan"));

        let mut params = BTreeMap::new();
        params.insert("fire_rating".to_owned(), "2HR".to_owned());
        let res = reg.evaluate_element_visibility("L01-PLAN", "Wall", &params, Some((0.0, 2.8)))?;
        assert!(res.visible);
        assert!(!res.halftone);
        assert_eq!(res.override_hex.as_deref(), Some("#CC0000"));
        assert_eq!(res.range_band, Some(ViewRangeBand::Cut));

        // Overhead element renders dashed when overhead_dashed = true.
        let overhead = reg.evaluate_element_visibility(
            "L01-PLAN",
            "Beam",
            &BTreeMap::new(),
            Some((2.4, 2.9)),
        )?;
        assert!(overhead.visible);
        assert!(overhead.dashed);
        assert_eq!(overhead.range_band, Some(ViewRangeBand::Overhead));

        // Element in underlay range renders visible in halftone.
        let underlay = reg.evaluate_element_visibility(
            "L01-PLAN",
            "Slab",
            &BTreeMap::new(),
            Some((-3.0, -2.5)),
        )?;
        assert!(underlay.visible);
        assert!(underlay.halftone);
        assert_eq!(underlay.range_band, Some(ViewRangeBand::BelowRange));

        // Hidden by filter.
        let mut hidden_params = BTreeMap::new();
        hidden_params.insert("phase".to_owned(), "Temporary".to_owned());
        let hidden =
            reg.evaluate_element_visibility("L01-PLAN", "Wall", &hidden_params, Some((0.0, 2.8)))?;
        assert!(!hidden.visible);
        Ok(())
    }

    #[test]
    fn area_plan_compilation_and_validation() -> Result<(), DrawError> {
        let zones = vec![
            AreaZone {
                name: "Office A".to_owned(),
                category: AreaZoneKind::NetFloor,
                area_m2: 120.0,
            },
            AreaZone {
                name: "Office B".to_owned(),
                category: AreaZoneKind::NetFloor,
                area_m2: 80.0,
            },
            AreaZone {
                name: "Corridor".to_owned(),
                category: AreaZoneKind::Circulation,
                area_m2: 30.0,
            },
            AreaZone {
                name: "Lift Core".to_owned(),
                category: AreaZoneKind::Core,
                area_m2: 20.0,
            },
        ];
        let report = compile_area_plan(&zones, Some(500.0))?;
        assert!((report.gross_floor_area_m2 - 250.0).abs() < 1e-9);
        assert!((report.net_floor_area_m2 - 200.0).abs() < 1e-9);
        assert!((report.circulation_m2 - 30.0).abs() < 1e-9);
        assert!((report.efficiency_ratio - 0.8).abs() < 1e-9);
        assert_eq!(report.plot_ratio, Some(0.5));

        let bad_zone = vec![AreaZone {
            name: "Bad".to_owned(),
            category: AreaZoneKind::NetFloor,
            area_m2: -5.0,
        }];
        assert!(compile_area_plan(&bad_zone, None).is_err());
        assert!(compile_area_plan(&zones, Some(0.0)).is_err());
        Ok(())
    }

    #[test]
    fn scope_box_registration_assignment_and_multi_view_sync() -> Result<(), DrawError> {
        use cadr::hlr::{HlrConfig, ViewProjection};

        use crate::hatch::HatchPattern;
        use crate::paper::{PaperOrientation, PaperSize, TitleBlockSpec};
        use crate::scope_box::{CropAnnotationMode, ScopeBox};
        use crate::sheet::{DrawingSheet, SheetViewport};

        let mut reg = ViewRegistry::new();
        reg.register_scope_box(ScopeBox {
            id: "SB-CORE".to_owned(),
            name: "Core Zone".to_owned(),
            min_m: [0.0, 0.0, 0.0],
            max_m: [8.0, 6.0, 3.5],
            rotation_rad: 0.0,
            draw_boundary: true,
        })?;

        for (id, kind) in [
            ("V-PLAN", ViewKind::FloorPlan),
            ("V-RCP", ViewKind::ReflectedCeilingPlan),
            ("V-SEC", ViewKind::Section),
        ] {
            reg.create_view(ViewSpec {
                view_id: id.to_owned(),
                name: id.to_owned(),
                kind,
                discipline: ViewDiscipline::Architecture,
                scale: DrawingScale::scale_1_100(),
                view_range: None,
                underlay: None,
                filters: Vec::new(),
                template_name: None,
                scope_box_id: None,
            })?;
            reg.assign_scope_box(id, Some("SB-CORE"))?;
        }
        assert_eq!(reg.views_using_scope_box("SB-CORE").len(), 3);

        // Single scope box edit propagates to Plan, RCP, and Section viewports on sync.
        reg.update_scope_box(ScopeBox {
            id: "SB-CORE".to_owned(),
            name: "Core Zone Expanded".to_owned(),
            min_m: [0.0, 0.0, 0.0],
            max_m: [12.0, 8.0, 4.0],
            rotation_rad: 0.0,
            draw_boundary: true,
        })?;

        let mut sheet = DrawingSheet::new(
            PaperSize::IsoA3,
            PaperOrientation::Landscape,
            DrawingScale::scale_1_100(),
            TitleBlockSpec::default(),
        );
        for id in ["V-PLAN", "V-RCP", "V-SEC"] {
            sheet.add_viewport(SheetViewport {
                id: id.to_owned(),
                title: id.to_owned(),
                view: ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?,
                section: None,
                hlr_config: HlrConfig::default(),
                scale: DrawingScale::scale_1_100(),
                sheet_origin_mm: [80.0, 80.0],
                default_hatch: HatchPattern::SolidFill,
                hatch_by_solid: BTreeMap::new(),
                layer_by_solid: BTreeMap::new(),
                walls: Vec::new(),
                scope_box: None,
                crop_annotation_mode: CropAnnotationMode::default(),
            });
        }

        let synced = reg.sync_sheet_scope_boxes_by_id(&mut sheet)?;
        assert_eq!(synced, 3);
        for vp in &sheet.viewports {
            let sb = vp
                .scope_box
                .as_ref()
                .ok_or_else(|| DrawError::InvalidSheet("expected synced scope_box".to_owned()))?;
            assert!((sb.max_m[0] - 12.0).abs() < 1e-9);
            assert!((sb.max_m[2] - 4.0).abs() < 1e-9);
        }
        Ok(())
    }
}
