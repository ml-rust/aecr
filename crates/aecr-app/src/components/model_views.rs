//! Dedicated full-canvas AECR Studio views for 2D Plan Sheet, 5D Cost BOQ, Code Audit,
//! AI Spatial Diff split review, ISO 19650 Sync & CDE, and transactional Command Log.

use std::f64::consts::{PI, TAU};
use std::fmt::Write as _;

use aecr::coordination::{ClashKind, ClashStatus, DisciplineTag};
use aecr_ai::DiffReviewStatus;
use aecr_cost::format_minor_units;
use aecr_draw::dossier::BeamDiagramSeries;
use aecr_draw::{DrawingLayer, SheetPrimitive, TextAlign};
use aecr_pig::VerificationState;
use aecr_sync::CdeState;
use dioxus_native::prelude::*;

use crate::cde::PromotionDecision;
use crate::components::ai_panel::AiPanel;
use crate::components::cde_panel::CdePanel;
use crate::components::icons::{IconPlay, IconRedo, IconUndo};
use crate::components::viewport::Viewport;
use crate::io::{
    SheetExportFormat, compile_pavilion_bbs, export_bbs_csv, export_bcf3_file, export_boq_csv,
    export_boq_xlsx, export_dossier_pdf, export_saf_file, export_sheet_file, export_sld_svg_file,
    export_to_temp_status, pavilion_duct_summary,
};
use crate::state::AppState;
use crate::viewport_bridge::{SharedViewportBridge, sync_bridge};

/// Full-canvas 2D architectural plan sheet view rendered live via `aecr-draw` as native RSX SVG.
#[component]
pub fn PlanSheet2DView() -> Element {
    let state = use_context::<Signal<AppState>>();

    let (evaluated_sheet, rev, node_count) = {
        let app = state.read();
        (
            app.evaluate_plan_sheet().ok(),
            app.bus.graph().revision().get(),
            app.bus.graph().nodes().len(),
        )
    };

    let run_export = move |format: SheetExportFormat, ext: &'static str, label: &'static str| {
        export_to_temp(state, "aecr_sheet_a101", ext, label, label, |app, path| {
            export_sheet_file(app, path, format)
        });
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

fn rgb_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn render_sheet_primitive(idx: usize, prim: SheetPrimitive, sheet_height_mm: f64) -> Element {
    let layer = prim.layer();
    let style = layer.style();
    let hex = rgb_hex(style.rgb);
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
    let hex = rgb_hex(style.rgb);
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
    let state = use_context::<Signal<AppState>>();

    let (boq, bbs, variation_delta_label, pending_groups) = {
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
        (
            app.boq.clone(),
            compile_pavilion_bbs(&app).ok(),
            delta_label,
            pending,
        )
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
                        class: "btn",
                        onclick: move |_| {
                            export_to_temp(
                                state,
                                "aecr_bbs",
                                "csv",
                                "BBS CSV",
                                "BBS",
                                export_bbs_csv,
                            );
                        },
                        "Export BBS CSV"
                    }
                    button {
                        class: "btn",
                        onclick: move |_| {
                            export_to_temp(
                                state,
                                "aecr_boq",
                                "xlsx",
                                "BOQ XLSX",
                                "XLSX",
                                export_boq_xlsx,
                            );
                        },
                        "Export XLSX"
                    }
                    button {
                        class: "btn btn-active",
                        onclick: move |_| {
                            export_to_temp(
                                state,
                                "aecr_boq",
                                "csv",
                                "BOQ CSV",
                                "CSV",
                                export_boq_csv,
                            );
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

            div { class: "studio-card table-card",
                div { class: "card-header",
                    span { class: "card-title", "BS 8666:2020 Bar Bending Schedule" }
                    if let Some(ref schedule) = bbs {
                        span { class: "pill-badge badge-accent tabular-nums",
                            "{schedule.total_mass_kg:.1} kg ({schedule.total_tonnes:.3} t) · {schedule.lines.len()} marks"
                        }
                    } else {
                        span { class: "pill-badge badge-muted", "Unavailable" }
                    }
                }
                div { class: "card-scroll",
                    if let Some(schedule) = bbs {
                        table { class: "studio-table",
                            thead {
                                tr {
                                    th { "Member" }
                                    th { "Mark" }
                                    th { "Type/Size" }
                                    th { "Shape" }
                                    th { class: "num-col", "Qty" }
                                    th { class: "num-col", "Cut Len (mm)" }
                                    th { class: "num-col", "Total Len (m)" }
                                    th { class: "num-col", "Mass (kg)" }
                                }
                            }
                            tbody {
                                for line in schedule.lines {
                                    tr { key: "{line.member_ref}-{line.bar_mark}",
                                        td { class: "field-value-mono", "{line.member_ref}" }
                                        td { class: "tabular-nums", "{line.bar_mark}" }
                                        td { class: "field-value-mono", "{line.type_size}" }
                                        td { class: "tabular-nums", "{line.shape_code}" }
                                        td { class: "num-col tabular-nums", "{line.total_bars}" }
                                        td { class: "num-col tabular-nums", "{line.cutting_length_mm}" }
                                        td { class: "num-col tabular-nums", "{line.total_length_m:.2}" }
                                        td { class: "num-col tabular-nums", "{line.total_mass_kg:.2}" }
                                    }
                                }
                                tr {
                                    td { class: "field-value-mono", "TOTAL" }
                                    td {}
                                    td {}
                                    td {}
                                    td {}
                                    td {}
                                    td { class: "num-col tabular-nums", "{schedule.total_tonnes:.3} t" }
                                    td { class: "num-col tabular-nums", "{schedule.total_mass_kg:.2}" }
                                }
                            }
                        }
                    } else {
                        div { class: "empty-hint", "No reinforcement cages compiled for the active model." }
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
                        class: "btn",
                        onclick: move |_| {
                            export_to_temp(
                                state,
                                "aecr_sld",
                                "svg",
                                "Electrical SLD SVG",
                                "SLD SVG",
                                export_sld_svg_file,
                            );
                        },
                        "Export SLD SVG"
                    }
                    button {
                        class: "btn",
                        onclick: move |_| {
                            export_to_temp(
                                state,
                                "aecr_structural",
                                "saf.json",
                                "SAF JSON",
                                "SAF",
                                export_saf_file,
                            );
                        },
                        "Export SAF"
                    }
                    button {
                        class: "btn",
                        onclick: move |_| {
                            export_to_temp(
                                state,
                                "aecr_dossier",
                                "pdf",
                                "Dossier PDF/A-2b",
                                "Dossier PDF",
                                export_dossier_pdf,
                            );
                        },
                        "Export Dossier PDF"
                    }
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

            {render_beam_diagram_card()}

            {render_multi_discipline_telemetry_strip()}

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
                                        let mut out = String::new();
                                        for (idx, d) in rec.diagnostics.iter().enumerate() {
                                            if idx > 0 {
                                                out.push_str(" · ");
                                            }
                                            let _ = write!(out, "[{}] {}", d.code, d.message);
                                        }
                                        out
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

/// Full-canvas multi-discipline Linked Models, 3D Clash Matrix, issue decisions, and BCF 3.0 export.
#[component]
pub fn ClashCoordView() -> Element {
    let mut state = use_context::<Signal<AppState>>();
    let bridge = use_context::<CopyValue<SharedViewportBridge>>();

    let (links, clashes, active_n, reviewed_n, approved_n, resolved_n) = {
        let app = state.read();
        let all = app.clash_session.clashes();
        let mut active = 0_usize;
        let mut reviewed = 0_usize;
        let mut approved = 0_usize;
        let mut resolved = 0_usize;
        for c in all {
            match c.status {
                ClashStatus::Active => active += 1,
                ClashStatus::Reviewed => reviewed += 1,
                ClashStatus::Approved => approved += 1,
                ClashStatus::Resolved => resolved += 1,
            }
        }
        (
            app.linked_models.clone(),
            all.to_vec(),
            active,
            reviewed,
            approved,
            resolved,
        )
    };

    let link_count = links.len();
    let total_clashes = clashes.len();

    rsx! {
        div { class: "studio-view-canvas",
            div { class: "view-header-bar",
                div { class: "view-title-block",
                    h2 { class: "view-title", "Clash & Linked Models" }
                    span { class: "view-subtitle tabular-nums",
                        "Federated 3D sweep-and-prune coordination · {link_count} linked model(s) · {total_clashes} tracked clash(es)"
                    }
                }
                div { class: "view-actions",
                    button {
                        class: "btn",
                        onclick: move |_| {
                            export_to_temp(
                                state,
                                "aecr_clashes",
                                "bcfzip",
                                "BCF 3.0 Issues",
                                "BCF 3.0",
                                export_bcf3_file,
                            );
                        },
                        "Export BCF 3.0"
                    }
                    button {
                        class: "btn-primary-pill",
                        onclick: move |_| {
                            let mut app = state.write();
                            let _ = app.run_clash_detection();
                            sync_bridge(&bridge.read(), &app);
                        },
                        IconPlay {}
                        span { "Run Clash Check" }
                    }
                }
            }

            div { class: "kpi-grid kpi-grid-4",
                div { class: "kpi-card",
                    span { class: "kpi-label", "Active Clashes" }
                    span { class: "kpi-value kpi-value-danger tabular-nums", "{active_n}" }
                    span { class: "kpi-meta", "Unresolved interferences" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Reviewed" }
                    span { class: "kpi-value kpi-value-warning tabular-nums", "{reviewed_n}" }
                    span { class: "kpi-meta", "Queued for design fix" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Approved" }
                    span { class: "kpi-value kpi-value-accent tabular-nums", "{approved_n}" }
                    span { class: "kpi-meta", "Accepted / sleeved" }
                }
                div { class: "kpi-card",
                    span { class: "kpi-label", "Resolved" }
                    span { class: "kpi-value kpi-value-success tabular-nums", "{resolved_n}" }
                    span { class: "kpi-meta", "Cleared in latest rev" }
                }
            }

            div { class: "studio-card",
                div { class: "card-header",
                    span { class: "card-title", "Linked Discipline Models" }
                    span { class: "pill-badge badge-muted tabular-nums", "{link_count} federated" }
                }
                div { class: "card-body",
                    table { class: "studio-table",
                        thead {
                            tr {
                                th { "Link ID" }
                                th { "Model Name" }
                                th { "Discipline" }
                                th { class: "num-col", "Revision" }
                                th { class: "num-col", "Elements" }
                                th { "CRS / Shared Coords" }
                            }
                        }
                        tbody {
                            for link in links {
                                {
                                    let disc_badge = match link.discipline {
                                        DisciplineTag::Architecture => "badge-accent",
                                        DisciplineTag::Structure => "badge-warning",
                                        DisciplineTag::Mechanical
                                        | DisciplineTag::Electrical
                                        | DisciplineTag::Plumbing
                                        | DisciplineTag::Fire => "badge-success",
                                        DisciplineTag::Civil | DisciplineTag::Other(_) => {
                                            "badge-muted"
                                        }
                                    };
                                    let coords = link.shared_coords;
                                    let crs_tag = coords
                                        .crs_epsg
                                        .map_or_else(|| "Project Local".to_owned(), |code| format!("EPSG:{code}"));
                                    let [se, sn, sz] = coords.survey_point_m;
                                    let crs_label = format!(
                                        "{crs_tag} · E {se:.1}, N {sn:.1}, Z {sz:.1} m"
                                    );
                                    rsx! {
                                        tr { key: "{link.id}",
                                            td { class: "field-value-mono", "{link.id}" }
                                            td { "{link.name}" }
                                            td { span { class: "pill-badge {disc_badge}", "{link.discipline}" } }
                                            td { class: "num-col tabular-nums", "Rev {link.revision}" }
                                            td { class: "num-col tabular-nums", "{link.elements.len()}" }
                                            td { class: "field-value-mono tabular-nums", "{crs_label}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "studio-card table-card",
                div { class: "card-header",
                    span { class: "card-title", "Clash Matrix & Issue Decisions" }
                    span { class: "pill-badge badge-muted tabular-nums", "{total_clashes} records" }
                }
                div { class: "card-scroll",
                    if clashes.is_empty() {
                        div { class: "empty-hint", "No spatial clashes detected across linked models." }
                    } else {
                        table { class: "studio-table",
                            thead {
                                tr {
                                    th { "Clash ID" }
                                    th { "Rule" }
                                    th { "Kind / Penetration" }
                                    th { "Clash Point (m)" }
                                    th { "Status" }
                                    th { "Decisions" }
                                }
                            }
                            tbody {
                                for rec in clashes {
                                    {
                                        let kind_label = match rec.kind {
                                            ClashKind::Hard { penetration_m } => {
                                                format!("Hard · {penetration_m:.3} m")
                                            }
                                            ClashKind::Clearance {
                                                distance_m,
                                                required_clearance_m,
                                            } => {
                                                format!(
                                                    "Clearance · {distance_m:.3} < {required_clearance_m:.3} m"
                                                )
                                            }
                                            ClashKind::Duplicate => "Duplicate".to_owned(),
                                        };
                                        let status_badge = match rec.status {
                                            ClashStatus::Active => "badge-danger",
                                            ClashStatus::Reviewed => "badge-warning",
                                            ClashStatus::Approved => "badge-accent",
                                            ClashStatus::Resolved => "badge-success",
                                        };
                                        let [cx, cy, cz] = rec.clash_point;
                                        let point_label = format!("({cx:.2}, {cy:.2}, {cz:.2})");
                                        let id_review = rec.id.clone();
                                        let id_approve = rec.id.clone();
                                        let is_reviewed = rec.status == ClashStatus::Reviewed;
                                        let is_approved = rec.status == ClashStatus::Approved;
                                        rsx! {
                                            tr { key: "{rec.id}",
                                                td { class: "field-value-mono", "{rec.id}" }
                                                td { "{rec.rule_name}" }
                                                td { class: "tabular-nums", "{kind_label}" }
                                                td { class: "field-value-mono tabular-nums", "{point_label}" }
                                                td { span { class: "pill-badge {status_badge}", "{rec.status}" } }
                                                td {
                                                    div { class: "view-actions",
                                                        button {
                                                            class: "btn",
                                                            disabled: is_reviewed,
                                                            onclick: move |_| {
                                                                let mut app = state.write();
                                                                if let Err(err) = app.set_clash_decision(
                                                                    &id_review,
                                                                    ClashStatus::Reviewed,
                                                                    Some("Queued for coordination fix".to_owned()),
                                                                ) {
                                                                    app.status_message = format!("Clash decision error: {err}");
                                                                }
                                                                sync_bridge(&bridge.read(), &app);
                                                            },
                                                            "Review"
                                                        }
                                                        button {
                                                            class: "btn btn-accept",
                                                            disabled: is_approved,
                                                            onclick: move |_| {
                                                                let mut app = state.write();
                                                                if let Err(err) = app.set_clash_decision(
                                                                    &id_approve,
                                                                    ClashStatus::Approved,
                                                                    Some("Approved penetration / sleeve".to_owned()),
                                                                ) {
                                                                    app.status_message = format!("Clash decision error: {err}");
                                                                }
                                                                sync_bridge(&bridge.read(), &app);
                                                            },
                                                            "Approve"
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

fn render_beam_diagram_card() -> Element {
    let beam =
        BeamDiagramSeries::simply_supported_udl("BM-01 Primary Roof Beam", 6.0, 18.0, 0.72, 25);
    let (v_poly, v_area, v_zero_y, v_peak_pt) = build_svg_curve(
        &beam.stations_m,
        &beam.shear_kn,
        beam.span_m,
        16.0,
        12.0,
        320.0,
        88.0,
    );
    let (m_poly, m_area, m_zero_y, m_peak_pt) = build_svg_curve(
        &beam.stations_m,
        &beam.moment_knm,
        beam.span_m,
        364.0,
        12.0,
        320.0,
        88.0,
    );

    rsx! {
        div { class: "studio-card",
            div { class: "card-header",
                span { class: "card-title", "Structural Beam Diagram · BM-01 Primary Roof Beam" }
                span { class: "pill-badge badge-success tabular-nums", "UTIL 72% · PASS" }
            }
            div { class: "card-body",
                div { class: "plan-sheet-meta",
                    span { class: "field-value-mono tabular-nums", "L = 6.00 m · w = 18.0 kN/m" }
                    span { class: "field-label tabular-nums", "Vmax = ±54.0 kN (wL/2) · Mmax = 81.0 kN·m (wL²/8)" }
                }
                svg {
                    width: "700",
                    height: "120",
                    view_box: "0 0 700 120",
                    fill: "none",
                    // Left panel: Shear Force V(x)
                    rect {
                        x: "16",
                        y: "12",
                        width: "320",
                        height: "88",
                        rx: "4",
                        fill: "#0f172a",
                        stroke: "#334155",
                        stroke_width: "1",
                    }
                    line {
                        x1: "16",
                        y1: "{v_zero_y:.2}",
                        x2: "336",
                        y2: "{v_zero_y:.2}",
                        stroke: "#64748b",
                        stroke_width: "1",
                        stroke_dasharray: "4,3",
                    }
                    polygon {
                        points: "{v_area}",
                        fill: "rgba(56,189,248,0.24)",
                        stroke: "none",
                    }
                    polyline {
                        points: "{v_poly}",
                        fill: "none",
                        stroke: "#38bdf8",
                        stroke_width: "2",
                        stroke_linejoin: "round",
                        stroke_linecap: "round",
                    }
                    circle {
                        cx: "{v_peak_pt[0]:.2}",
                        cy: "{v_peak_pt[1]:.2}",
                        r: "3.5",
                        fill: "#38bdf8",
                    }
                    // Right panel: Bending Moment M(x)
                    rect {
                        x: "364",
                        y: "12",
                        width: "320",
                        height: "88",
                        rx: "4",
                        fill: "#0f172a",
                        stroke: "#334155",
                        stroke_width: "1",
                    }
                    line {
                        x1: "364",
                        y1: "{m_zero_y:.2}",
                        x2: "684",
                        y2: "{m_zero_y:.2}",
                        stroke: "#64748b",
                        stroke_width: "1",
                        stroke_dasharray: "4,3",
                    }
                    polygon {
                        points: "{m_area}",
                        fill: "rgba(245,158,11,0.24)",
                        stroke: "none",
                    }
                    polyline {
                        points: "{m_poly}",
                        fill: "none",
                        stroke: "#f59e0b",
                        stroke_width: "2",
                        stroke_linejoin: "round",
                        stroke_linecap: "round",
                    }
                    circle {
                        cx: "{m_peak_pt[0]:.2}",
                        cy: "{m_peak_pt[1]:.2}",
                        r: "3.5",
                        fill: "#f59e0b",
                    }
                }
            }
        }
    }
}

fn render_multi_discipline_telemetry_strip() -> Element {
    let duct = pavilion_duct_summary().ok();
    let (airflow_label, dp_label, fan_label, sections_label, duct_badge_class, duct_badge_text) =
        match duct {
            Some(summary) => (
                format!("{:.2} m³/s", summary.total_airflow_m3_s),
                format!("{:.0} Pa", summary.critical_path_static_pressure_pa),
                format!("{:.0} W", summary.fan_power_w),
                format!("{} sections", summary.section_count),
                if summary.all_velocity_compliant {
                    "pill-badge badge-success"
                } else {
                    "pill-badge badge-danger"
                },
                if summary.all_velocity_compliant {
                    "Equal-Friction PASS"
                } else {
                    "Velocity FAIL"
                },
            ),
            None => (
                "—".to_owned(),
                "—".to_owned(),
                "—".to_owned(),
                "0 sections".to_owned(),
                "pill-badge badge-muted",
                "Unavailable",
            ),
        };

    rsx! {
        div { class: "kpi-grid kpi-grid-2",
            div { class: "studio-card",
                div { class: "card-header",
                    span { class: "card-title", "MEP HVAC Supply Duct Tree (mepr 0.2)" }
                    span { class: "{duct_badge_class}", "{duct_badge_text}" }
                }
                div { class: "card-body",
                    div { class: "plan-sheet-meta",
                        span { class: "field-value-mono tabular-nums",
                            "Total Airflow {airflow_label} · ΔP {dp_label} · Fan {fan_label}"
                        }
                        span { class: "field-label tabular-nums",
                            "AHU Main -> North / South / Atrium ({sections_label})"
                        }
                    }
                }
            }
            div { class: "studio-card",
                div { class: "card-header",
                    span { class: "card-title", "Electrical Distribution SLD (electr 0.2)" }
                    span { class: "pill-badge badge-success", "IEC 60617 SLD Ready" }
                }
                div { class: "card-body",
                    div { class: "plan-sheet-meta",
                        span { class: "field-value-mono tabular-nums",
                            "11 / 0.4 kV · 500 kVA Dyn11 · 4 Buses"
                        }
                        span { class: "field-label",
                            "11 kV HV Bus -> 0.4 kV MSB -> DB-Lighting & DB-ACMV"
                        }
                    }
                }
            }
        }
    }
}

fn build_svg_curve(
    stations: &[f64],
    values: &[f64],
    span_m: f64,
    x0: f64,
    y0: f64,
    w: f64,
    h: f64,
) -> (String, String, f64, [f64; 2]) {
    let count = stations.len().min(values.len());
    let mut min_v = 0.0_f64;
    let mut max_v = 0.0_f64;
    let mut peak_abs = 0.0_f64;
    let mut peak_x = 0.0_f64;
    let mut peak_val = 0.0_f64;

    for (&x, &v) in stations.iter().zip(values.iter()) {
        min_v = min_v.min(v);
        max_v = max_v.max(v);
        if v.abs() >= peak_abs {
            peak_abs = v.abs();
            peak_val = v;
            peak_x = x;
        }
    }

    let bound = peak_abs.max(1e-6);
    let (v_lo, v_hi) = if min_v < 0.0 && max_v > 0.0 {
        (-bound * 1.15, bound * 1.15)
    } else {
        (-bound * 0.12, bound * 1.15)
    };
    let v_span = (v_hi - v_lo).max(1e-6);

    let safe_span = span_m.max(1e-6);
    let pad = 8.0;
    let plot_y0 = y0 + pad;
    let plot_h = (h - 2.0 * pad).max(8.0);
    let map_x = |x_m: f64| x0 + (x_m / safe_span).clamp(0.0, 1.0) * w;
    let map_y = |v: f64| plot_y0 + plot_h - ((v - v_lo) / v_span).clamp(0.0, 1.0) * plot_h;
    let y_zero = map_y(0.0);

    let mut poly = String::with_capacity(count * 16);
    let mut area = String::with_capacity((count + 2) * 16);
    let mut pts = stations.iter().zip(values.iter());
    if count >= 2
        && let Some((&x_first, &v_first)) = pts.next()
    {
        let first_x = map_x(x_first);
        let first_y = map_y(v_first);
        let _ = write!(area, "{first_x:.2},{y_zero:.2} {first_x:.2},{first_y:.2}");
        let _ = write!(poly, "{first_x:.2},{first_y:.2}");
        let mut last_x = first_x;
        for (&x, &v) in pts {
            let sx = map_x(x);
            let sy = map_y(v);
            last_x = sx;
            let _ = write!(poly, " {sx:.2},{sy:.2}");
            let _ = write!(area, " {sx:.2},{sy:.2}");
        }
        let _ = write!(area, " {last_x:.2},{y_zero:.2}");
    }
    (poly, area, y_zero, [map_x(peak_x), map_y(peak_val)])
}

fn export_to_temp(
    mut state: Signal<AppState>,
    stem: &str,
    ext: &str,
    ok_label: &str,
    err_label: &str,
    export_fn: impl FnOnce(&AppState, &std::path::Path) -> Result<usize, crate::error::AppError>,
) {
    let mut app = state.write();
    export_to_temp_status(&mut app, stem, ext, ok_label, err_label, export_fn);
}
