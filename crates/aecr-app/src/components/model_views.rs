//! Dedicated full-canvas AECR Studio views for 2D Plan Sheet, 5D Cost BOQ, Code Audit,
//! AI Spatial Diff split review, ISO 19650 Sync & CDE, and transactional Command Log.

use std::f64::consts::{PI, TAU};
use std::fmt::Write as _;
use std::path::PathBuf;

use aecr_ai::DiffReviewStatus;
use aecr_cost::format_minor_units;
use aecr_draw::{DrawingLayer, SheetPrimitive, TextAlign};
use aecr_pig::VerificationState;
use aecr_sync::CdeState;
use dioxus_native::prelude::*;

use crate::cde::PromotionDecision;
use crate::components::ai_panel::AiPanel;
use crate::components::cde_panel::CdePanel;
use crate::components::icons::{IconPlay, IconRedo, IconUndo};
use crate::components::viewport::Viewport;
use crate::io::{SheetExportFormat, export_boq_csv, export_sheet_file};
use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Full-canvas 2D architectural plan sheet view rendered live via `aecr-draw` as native RSX SVG.
#[component]
pub fn PlanSheet2DView() -> Element {
    let mut state = use_context::<Signal<AppState>>();

    let (evaluated_sheet, rev, node_count) = {
        let app = state.read();
        (
            app.evaluate_plan_sheet().ok(),
            app.bus.graph().revision().get(),
            app.bus.graph().nodes().len(),
        )
    };

    let mut run_export = move |format: SheetExportFormat,
                               ext: &'static str,
                               label: &'static str| {
        let mut app = state.write();
        let path = temp_export_path("aecr_sheet_a101", ext);
        match export_sheet_file(&app, &path, format) {
            Ok(bytes) => {
                app.status_message = format!("Exported {label} ({bytes} B) -> {}", path.display());
            }
            Err(err) => {
                app.status_message = format!("{label} export error: {err}");
            }
        }
    };

    rsx! {
        div { class: "studio-view-canvas",
            div { class: "view-header-bar",
                div { class: "view-title-block",
                    h2 { class: "view-title", "2D Plan Sheet" }
                    span { class: "view-subtitle tabular-nums",
                        "Sheet A-101 · Ground Floor Plan · Scale 1:100 · Rev R{rev} · {node_count} nodes"
                    }
                }
                div { class: "view-actions",
                    button {
                        class: "btn",
                        onclick: move |_| run_export(SheetExportFormat::PdfA2b, "pdf", "PDF/A-2b"),
                        "Export PDF/A-2b"
                    }
                    button {
                        class: "btn",
                        onclick: move |_| run_export(SheetExportFormat::DxfR2000, "dxf", "DXF"),
                        "Export DXF"
                    }
                    button {
                        class: "btn btn-active",
                        onclick: move |_| run_export(SheetExportFormat::Svg, "svg", "SVG"),
                        "Export SVG"
                    }
                }
            }

            div { class: "studio-card plan-sheet-frame",
                div { class: "plan-sheet-meta",
                    span { class: "pill-badge badge-accent", "A-101" }
                    span { class: "field-value-mono", "GROUND FLOOR PLAN" }
                    span { class: "field-label", "ISO A3 Landscape · 1:100 · Analytic HLR + Symbolic Cut" }
                }
                div { class: "plan-svg-stage",
                    if let Some(sheet) = evaluated_sheet {
                        {
                            let w = sheet.width_mm;
                            let h = sheet.height_mm;
                            let view_box = format!("0 0 {w:.2} {h:.2}");
                            let mut vector_prims = Vec::new();
                            let mut text_prims = Vec::new();
                            for prim in sheet.primitives {
                                if matches!(prim, SheetPrimitive::Text { .. }) {
                                    text_prims.push(prim);
                                } else {
                                    vector_prims.push(prim);
                                }
                            }
                            rsx! {
                                div { class: "sheet-canvas-wrap",
                                    svg {
                                        class: "sheet-svg",
                                        width: "960",
                                        height: "678",
                                        view_box: "{view_box}",
                                        fill: "none",
                                        rect {
                                            x: "0",
                                            y: "0",
                                            width: "{w:.2}",
                                            height: "{h:.2}",
                                            fill: "#ffffff",
                                            stroke: "#cbd5e1",
                                            stroke_width: "0.4",
                                        }
                                        for (idx, prim) in vector_prims.into_iter().enumerate() {
                                            {render_sheet_primitive(idx, prim, h)}
                                        }
                                    }
                                    for (idx, prim) in text_prims.into_iter().enumerate() {
                                        {render_sheet_text_overlay(idx, prim, w, h)}
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "empty-hint", "No 2D plan geometry available." }
                    }
                }
            }
        }
    }
}

fn render_sheet_primitive(idx: usize, prim: SheetPrimitive, sheet_height_mm: f64) -> Element {
    let layer = prim.layer();
    let style = layer.style();
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        style.rgb[0], style.rgb[1], style.rgb[2]
    );
    let lw = format!("{:.3}", (style.lineweight_mm * 1.15).max(0.24));
    let dash = style.linetype.svg_dasharray().unwrap_or("");
    let to_y = |y_mm: f64| sheet_height_mm - y_mm;

    match prim {
        SheetPrimitive::Line { a, b, .. } => {
            let x1 = format!("{:.2}", a[0]);
            let y1 = format!("{:.2}", to_y(a[1]));
            let x2 = format!("{:.2}", b[0]);
            let y2 = format!("{:.2}", to_y(b[1]));
            if dash.is_empty() {
                rsx! {
                    line {
                        key: "l-{idx}",
                        x1: "{x1}",
                        y1: "{y1}",
                        x2: "{x2}",
                        y2: "{y2}",
                        stroke: "{hex}",
                        stroke_width: "{lw}",
                        stroke_linecap: "round",
                    }
                }
            } else {
                rsx! {
                    line {
                        key: "l-{idx}",
                        x1: "{x1}",
                        y1: "{y1}",
                        x2: "{x2}",
                        y2: "{y2}",
                        stroke: "{hex}",
                        stroke_width: "{lw}",
                        stroke_dasharray: "{dash}",
                        stroke_linecap: "round",
                    }
                }
            }
        }
        SheetPrimitive::Polygon { rings, fill, .. } => {
            let mut d = String::new();
            for ring in &rings {
                if ring.len() < 2 {
                    continue;
                }
                if !d.is_empty() {
                    d.push(' ');
                }
                for (i, &[x, y]) in ring.iter().enumerate() {
                    let cmd = if i == 0 { 'M' } else { 'L' };
                    let _ = write!(d, "{cmd} {:.2} {:.2} ", x, to_y(y));
                }
                d.push('Z');
            }
            if d.is_empty() {
                return rsx! {};
            }
            let fill_col = if fill { hex.as_str() } else { "none" };
            let stroke_col = if fill { "none" } else { hex.as_str() };
            rsx! {
                path {
                    key: "p-{idx}",
                    d: "{d}",
                    fill: "{fill_col}",
                    fill_rule: "evenodd",
                    stroke: "{stroke_col}",
                    stroke_width: "{lw}",
                    stroke_linejoin: "round",
                }
            }
        }
        SheetPrimitive::Circle { center, radius, .. } => {
            let cx = format!("{:.2}", center[0]);
            let cy = format!("{:.2}", to_y(center[1]));
            let r = format!("{:.2}", radius);
            let fill_col = if layer == DrawingLayer::Grid {
                "#ffffff"
            } else {
                "none"
            };
            rsx! {
                circle {
                    key: "c-{idx}",
                    cx: "{cx}",
                    cy: "{cy}",
                    r: "{r}",
                    fill: "{fill_col}",
                    stroke: "{hex}",
                    stroke_width: "{lw}",
                }
            }
        }
        SheetPrimitive::Arc {
            center,
            radius,
            start_angle_rad,
            end_angle_rad,
            ..
        } => {
            let raw = end_angle_rad - start_angle_rad;
            let sweep = if raw.abs() <= 1e-12 {
                0.0
            } else if raw > 0.0 {
                if raw >= TAU - 1e-6 { TAU } else { raw }
            } else {
                raw.rem_euclid(TAU)
            };
            if sweep <= 1e-6 {
                return rsx! {};
            }
            let (s0, c0) = start_angle_rad.sin_cos();
            let p0 = [center[0] + radius * c0, to_y(center[1] + radius * s0)];
            let d = if sweep >= TAU - 1e-6 {
                let mid = start_angle_rad + PI;
                let (sm, cm) = mid.sin_cos();
                let pm = [center[0] + radius * cm, to_y(center[1] + radius * sm)];
                format!(
                    "M {:.2} {:.2} A {:.2} {:.2} 0 0 0 {:.2} {:.2} A {:.2} {:.2} 0 0 0 {:.2} {:.2}",
                    p0[0], p0[1], radius, radius, pm[0], pm[1], radius, radius, p0[0], p0[1]
                )
            } else {
                let end = start_angle_rad + sweep;
                let (s1, c1) = end.sin_cos();
                let p1 = [center[0] + radius * c1, to_y(center[1] + radius * s1)];
                let large = u8::from(sweep > PI);
                format!(
                    "M {:.2} {:.2} A {:.2} {:.2} 0 {large} 0 {:.2} {:.2}",
                    p0[0], p0[1], radius, radius, p1[0], p1[1]
                )
            };
            rsx! {
                path {
                    key: "a-{idx}",
                    d: "{d}",
                    fill: "none",
                    stroke: "{hex}",
                    stroke_width: "{lw}",
                }
            }
        }
        SheetPrimitive::Text { .. } => rsx! {},
    }
}

fn render_sheet_text_overlay(
    idx: usize,
    prim: SheetPrimitive,
    sheet_width_mm: f64,
    sheet_height_mm: f64,
) -> Element {
    let SheetPrimitive::Text {
        pos,
        height_mm,
        content,
        layer,
        align,
    } = prim
    else {
        return rsx! {};
    };
    let style = layer.style();
    let hex = format!(
        "#{:02x}{:02x}{:02x}",
        style.rgb[0], style.rgb[1], style.rgb[2]
    );
    let left_pct = (pos[0] / sheet_width_mm) * 100.0;
    let top_pct = ((sheet_height_mm - pos[1]) / sheet_height_mm) * 100.0;
    let px_per_mm = 678.0 / sheet_height_mm;
    let font_px = (height_mm * px_per_mm * 1.05).clamp(7.5, 16.0);
    let translate_x = match align {
        TextAlign::Left => "0%",
        TextAlign::Center => "-50%",
        TextAlign::Right => "-100%",
    };
    let inline_style = format!(
        "left: {left_pct:.3}%; top: {top_pct:.3}%; font-size: {font_px:.1}px; color: {hex}; transform: translate({translate_x}, -72%);"
    );
    rsx! {
        span {
            key: "txt-{idx}",
            class: "sheet-text-label",
            style: "{inline_style}",
            "{content}"
        }
    }
}

/// Full-canvas 5D Bill of Quantities view with 4 KPI summary cards and tabular breakdown.
#[component]
pub fn CostBoq5DView() -> Element {
    let mut state = use_context::<Signal<AppState>>();

    let (boq, variation_delta_label, pending_groups) = {
        let app = state.read();
        let pending = app
            .diff_session
            .groups()
            .iter()
            .filter(|g| g.status == DiffReviewStatus::Pending)
            .count();
        let delta_label = app
            .diff_session
            .groups()
            .iter()
            .find(|g| g.status == DiffReviewStatus::Pending)
            .and_then(
                |g| match (g.estimated_cost_delta_minor, g.currency.as_ref()) {
                    (Some(delta), Some(cur)) => {
                        Some(format!("+{} {}", cur.0, format_minor_units(delta, cur)))
                    }
                    _ => None,
                },
            )
            .unwrap_or_else(|| "0.00".to_owned());
        (app.boq.clone(), delta_label, pending)
    };

    let (total_label, line_count, region_code, currency_code, lines, currency) = match boq {
        Some(doc) => (
            format!("{} {}", doc.currency.0, doc.total_formatted()),
            doc.lines.len(),
            doc.region.as_str().to_owned(),
            doc.currency.0.clone(),
            doc.lines,
            Some(doc.currency),
        ),
        None => (
            "0.00".to_owned(),
            0,
            "ISO".to_owned(),
            "USD".to_owned(),
            Vec::new(),
            None,
        ),
    };

    rsx! {
        div { class: "studio-view-canvas",
            div { class: "view-header-bar",
                div { class: "view-title-block",
                    h2 { class: "view-title", "5D Cost BOQ" }
                    span { class: "view-subtitle",
                        "Live deterministic quantity takeoff compiled directly from B-Rep solids"
                    }
                }
                div { class: "view-actions",
                    button {
                        class: "btn btn-active",
                        onclick: move |_| {
                            let mut app = state.write();
                            let path = temp_export_path("aecr_boq", "csv");
                            match export_boq_csv(&app, &path) {
                                Ok(bytes) => {
                                    app.status_message =
                                        format!("Exported BOQ CSV ({bytes} B) -> {}", path.display());
                                }
                                Err(err) => {
                                    app.status_message = format!("CSV export error: {err}");
                                }
                            }
                        },
                        "Export CSV"
                    }
                }
            }

            div { class: "kpi-grid kpi-grid-4",
                div { class: "kpi-card",
                    span { class: "kpi-label", "Total Project Cost" }
                    span { class: "kpi-value tabular-nums", "{total_label}" }
                    span { class: "kpi-meta", "Live B-Rep takeoff" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Measured Elements" }
                    span { class: "kpi-value tabular-nums", "{line_count}" }
                    span { class: "kpi-meta", "Verified BOQ line items" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Rate Book" }
                    span { class: "kpi-value", "iso/generic" }
                    span { class: "kpi-meta", "Region {region_code} · {currency_code}" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Active Variation Delta" }
                    span { class: "kpi-value kpi-value-accent tabular-nums", "{variation_delta_label}" }
                    span { class: "kpi-meta", "{pending_groups} pending AI proposal(s)" }
                }
            }

            div { class: "studio-card table-card",
                div { class: "card-header",
                    span { class: "card-title", "Bill of Quantities Breakdown" }
                    span { class: "pill-badge badge-muted tabular-nums", "{line_count} items" }
                }
                div { class: "card-scroll",
                    if let Some(cur) = currency {
                        table { class: "studio-table",
                            thead {
                                tr {
                                    th { "#" }
                                    th { "Rate Code" }
                                    th { "Description" }
                                    th { class: "num-col", "Net Qty" }
                                    th { "Unit" }
                                    th { class: "num-col", "Amount ({currency_code})" }
                                }
                            }
                            tbody {
                                for line in lines {
                                    {
                                        let amount = format_minor_units(line.amount_minor, &cur);
                                        rsx! {
                                            tr { key: "{line.item_no}",
                                                td { class: "tabular-nums", "{line.item_no}" }
                                                td { class: "field-value-mono", "{line.rate_code}" }
                                                td { "{line.description}" }
                                                td { class: "num-col tabular-nums", "{line.net_qty:.2}" }
                                                td { "{line.unit:?}" }
                                                td { class: "num-col tabular-nums", "{amount}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "empty-hint", "No BOQ compiled for the active model." }
                    }
                }
            }
        }
    }
}

/// Full-canvas Code Audit view with 3 KPI cards and Tier 1 & Tier 2 verification table.
#[component]
pub fn CodeAuditView() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let ((pass, fail, stale), records, has_tier2) = {
        let app = state.read();
        let recs: Vec<_> = app.verification.records().values().cloned().collect();
        (
            app.verification_summary(),
            recs,
            app.last_tier2_report.is_some(),
        )
    };

    rsx! {
        div { class: "studio-view-canvas",
            div { class: "view-header-bar",
                div { class: "view-title-block",
                    h2 { class: "view-title", "Code Audit & Physics" }
                    span { class: "view-subtitle",
                        "Deterministic 3-tier verification pipeline over active PIG revision"
                    }
                }
                div { class: "view-actions",
                    button {
                        class: "btn-primary-pill",
                        onclick: move |_| {
                            let mut app = state.write();
                            if let Err(err) = app.run_tier2_verification() {
                                app.status_message = format!("Physics error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        IconPlay {}
                        span { "Run All Tier 2 Physics" }
                    }
                }
            }

            div { class: "kpi-grid kpi-grid-3",
                div { class: "kpi-card",
                    span { class: "kpi-label", "Fresh Pass" }
                    span { class: "kpi-value kpi-value-success tabular-nums", "{pass}" }
                    span { class: "kpi-meta", "Verified at current revision" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Stale Checks" }
                    span { class: "kpi-value kpi-value-warning tabular-nums", "{stale}" }
                    span { class: "kpi-meta", "Awaiting re-evaluation" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Failing Checks" }
                    span { class: "kpi-value kpi-value-danger tabular-nums", "{fail}" }
                    span { class: "kpi-meta", "Unwaived error diagnostics" }
                }
            }

            div { class: "studio-card table-card",
                div { class: "card-header",
                    span { class: "card-title", "Verification Registry" }
                    span { class: "pill-badge badge-muted",
                        if has_tier2 { "Tier 1 + Tier 2 Active" } else { "Tier 1 Active" }
                    }
                }
                div { class: "card-scroll",
                    table { class: "studio-table",
                        thead {
                            tr {
                                th { "Check" }
                                th { "Tier" }
                                th { "Status" }
                                th { class: "num-col", "Revision" }
                                th { "Diagnostics" }
                            }
                        }
                        tbody {
                            for rec in records {
                                {
                                    let badge = match rec.state {
                                        VerificationState::FreshPass => "badge-success",
                                        VerificationState::FreshFail => "badge-danger",
                                        VerificationState::Stale | VerificationState::Unchecked => {
                                            "badge-warning"
                                        }
                                    };
                                    let summary = if rec.diagnostics.is_empty() {
                                        "Pass — no findings".to_owned()
                                    } else {
                                        rec.diagnostics
                                            .iter()
                                            .map(|d| format!("[{}] {}", d.code, d.message))
                                            .collect::<Vec<_>>()
                                            .join(" · ")
                                    };
                                    rsx! {
                                        tr { key: "{rec.check:?}",
                                            td { class: "field-value-mono", "{rec.check:?}" }
                                            td { "{rec.tier:?}" }
                                            td { span { class: "pill-badge {badge}", "{rec.state:?}" } }
                                            td { class: "num-col tabular-nums", "Rev {rec.revision.get()}" }
                                            td { "{summary}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Split studio view pairing the live 3D diff viewport with the Sovereign AI review card.
#[component]
pub fn AiDiffView() -> Element {
    rsx! {
        div { class: "studio-split-view",
            div { class: "split-left",
                Viewport { compact: true }
            }
            div { class: "split-right",
                section { class: "studio-card full-height-card",
                    div { class: "card-header",
                        span { class: "card-title", "AI Spatial Diff & MCP Tools" }
                        span { class: "pill-badge badge-accent", "Non-Mutating Sandbox" }
                    }
                    div { class: "card-scroll",
                        AiPanel {}
                    }
                }
            }
        }
    }
}

/// ISO 19650 Common Data Environment lifecycle stepper, promotion gate checklist, and borrow locks.
#[component]
pub fn SyncCdeView() -> Element {
    let state = use_context::<Signal<AppState>>();

    let (cde_state, gate_decision) = {
        let app = state.read();
        let st = app.cde.state();
        let decision = match st {
            CdeState::WorkInProgress => Some(app.check_cde_promotion(CdeState::Shared)),
            CdeState::Shared => Some(app.check_cde_promotion(CdeState::Published)),
            CdeState::Published | CdeState::Archived => None,
        };
        (st, decision)
    };

    let stages = [
        ("01", "Work in Progress", "Active authoring"),
        ("02", "Shared", "Cross-discipline coordination"),
        ("03", "Published", "Issued for construction"),
        ("04", "Archived", "Immutable project record"),
    ];

    let active_idx = match cde_state {
        CdeState::WorkInProgress => 0_usize,
        CdeState::Shared => 1_usize,
        CdeState::Published => 2_usize,
        CdeState::Archived => 3_usize,
    };

    let (gate_title, blockers) = match (cde_state, gate_decision) {
        (CdeState::WorkInProgress, Some(PromotionDecision::Allowed)) => {
            ("Promotion Gate: WIP -> Shared (Ready)", Vec::new())
        }
        (CdeState::WorkInProgress, Some(PromotionDecision::Blocked(reasons))) => {
            ("Promotion Gate: WIP -> Shared (Blocked)", reasons)
        }
        (CdeState::Shared, Some(PromotionDecision::Allowed)) => {
            ("Promotion Gate: Shared -> Published (Ready)", Vec::new())
        }
        (CdeState::Shared, Some(PromotionDecision::Blocked(reasons))) => {
            ("Promotion Gate: Shared -> Published (Blocked)", reasons)
        }
        (CdeState::Published, _) => ("Promotion Gate: Published (Immutable)", Vec::new()),
        (CdeState::Archived, _) | (_, None) => ("Promotion Gate: Archived (Immutable)", Vec::new()),
    };

    let is_clear = blockers.is_empty();

    rsx! {
        div { class: "studio-view-canvas",
            div { class: "view-header-bar",
                div { class: "view-title-block",
                    h2 { class: "view-title", "Sync & ISO 19650 CDE" }
                    span { class: "view-subtitle",
                        "Container lifecycle transitions, verification gates, and workset borrow leases"
                    }
                }
            }

            div { class: "stepper-row",
                for (idx, (code, title, desc)) in stages.into_iter().enumerate() {
                    {
                        let step_class = if idx < active_idx {
                            "stepper-step stepper-done"
                        } else if idx == active_idx {
                            "stepper-step stepper-active"
                        } else {
                            "stepper-step"
                        };
                        rsx! {
                            div { key: "{code}", class: "{step_class}",
                                span { class: "stepper-code tabular-nums", "{code}" }
                                div { class: "stepper-copy",
                                    span { class: "stepper-title", "{title}" }
                                    span { class: "stepper-desc", "{desc}" }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "studio-card",
                div { class: "card-header",
                    span { class: "card-title", "{gate_title}" }
                    span {
                        class: if is_clear {
                            "pill-badge badge-success"
                        } else {
                            "pill-badge badge-danger"
                        },
                        if is_clear { "CLEAR" } else { "BLOCKED" }
                    }
                }
                div { class: "card-body",
                    if is_clear {
                        div { class: "empty-hint", "All deterministic promotion prerequisites satisfied." }
                    } else {
                        for reason in blockers {
                            div { key: "{reason}", class: "gate-blocker-item", "• {reason}" }
                        }
                    }
                }
            }

            div { class: "studio-card table-card",
                div { class: "card-header",
                    span { class: "card-title", "Container Controls & Workset Borrow Locks" }
                }
                div { class: "card-scroll",
                    CdePanel {}
                }
            }
        }
    }
}

/// Full transactional `CommandBus` audit history table with Undo/Redo controls.
#[component]
pub fn CommandLogView() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let (history, can_undo, can_redo, rev) = {
        let app = state.read();
        (
            app.bus.history().to_vec(),
            app.bus.can_undo(),
            app.bus.can_redo(),
            app.bus.graph().revision().get(),
        )
    };

    rsx! {
        div { class: "studio-view-canvas",
            div { class: "view-header-bar",
                div { class: "view-title-block",
                    h2 { class: "view-title", "Command Log" }
                    span { class: "view-subtitle tabular-nums",
                        "Immutable Merkle-hashed CommandBus transaction history · Active Rev {rev}"
                    }
                }
                div { class: "view-actions",
                    button {
                        class: "btn",
                        disabled: !can_undo,
                        onclick: move |_| {
                            let mut app = state.write();
                            if let Err(err) = app.undo() {
                                app.status_message = format!("Undo error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        IconUndo {}
                        span { "Undo" }
                    }
                    button {
                        class: "btn",
                        disabled: !can_redo,
                        onclick: move |_| {
                            let mut app = state.write();
                            if let Err(err) = app.redo() {
                                app.status_message = format!("Redo error: {err}");
                            }
                            sync_bridge(&bridge.read(), &app);
                        },
                        IconRedo {}
                        span { "Redo" }
                    }
                }
            }

            div { class: "studio-card table-card",
                div { class: "card-header",
                    span { class: "card-title", "Transaction Audit Trail" }
                    span { class: "pill-badge badge-muted tabular-nums", "{history.len()} tx" }
                }
                div { class: "card-scroll",
                    table { class: "studio-table",
                        thead {
                            tr {
                                th { class: "num-col", "Seq" }
                                th { class: "num-col", "Rev" }
                                th { "Actor" }
                                th { class: "num-col", "Commands" }
                                th { class: "num-col", "Affected Nodes" }
                                th { "Post Root Hash" }
                            }
                        }
                        tbody {
                            for rec in history.into_iter().rev() {
                                {
                                    let short_hash: String =
                                        rec.post_root_hash.to_hex().chars().take(16).collect();
                                    rsx! {
                                        tr { key: "{rec.seq}",
                                            td { class: "num-col tabular-nums", "#{rec.seq}" }
                                            td { class: "num-col tabular-nums", "Rev {rec.revision.get()}" }
                                            td { "{rec.actor.as_str()}" }
                                            td { class: "num-col tabular-nums", "{rec.commands.len()}" }
                                            td { class: "num-col tabular-nums", "{rec.affected_nodes.len()}" }
                                            td { class: "field-value-mono tabular-nums", "{short_hash}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn temp_export_path(stem: &str, ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{stem}.{ext}"))
}
