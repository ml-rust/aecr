# Building Code & Rate Data Packs

Versioned, source-cited JSON data packs for statutory compliance rules and regional cost rates.

## Directory Layout

| Path | Scope | Contents |
| --- | --- | --- |
| `iso/baseline_building_code.json` | Global baseline | `iso-baseline` statutory pack aligned with ISO 21542, ISO 23932-1, and ISO 17772-1 |
| `iso/generic_si_rates.json` | Global baseline | `iso-generic-si-sample` baseline SI building and civil rate pack (`USD`) |
| `my/peninsular_ubbl_1984_2021.json` | Malaysia (Peninsular) | `my-peninsular-ubbl` statutory pack (UBBL 1984 / 2021 Amendment, `dbkl`, `mbsa`, `ppj`) |
| `my/sarawak_sbo_1994.json` | Malaysia (Sarawak) | `my-sarawak-sbo` statutory pack (Sarawak Building Ordinance 1994, `dbku`, `mbks`) |
| `my/sabah_by_laws.json` | Malaysia (Sabah) | `my-sabah-bylaws` statutory pack (Sabah Building By-Laws 1983, `dbkk`) |
| `my/jkr_sor_building_sample.json` | Malaysia (Building) | `jkr-sor-building-sample` JKR Schedule of Rates (`MYR`, state factors `MY-01`..`MY-16`) |
| `my/mycesmm2_civil_sample.json` | Malaysia (Civil) | `mycesmm2-civil-sample` MyCESMM2 civil engineering rate pack (`MYR`) |

Place new country or regional packs under `data/packs/<country-code>/`.

## Adding a Statutory Rule Pack

Load any external JSON pack via `StatutoryRulePack::from_json_str` and pass it to `ComplianceEngine::evaluate(&input, &pack)`. Built-in packs load via `StatutoryRulePack::builtin(id)` and `ComplianceEngine::evaluate_builtin(&input)`.

### Identifier Rules

- `jurisdiction`: Non-empty lowercase ASCII slug matching `[a-z0-9][a-z0-9_-]*[a-z0-9]` (for example, `us-ibc-2024`, `uk-approved-docs`, `eu-sample`).
- `supported_authorities`: Non-empty list of lowercase authority slugs that must include `"default"` without duplicates.

### Required Rule Pack Sections

1. `jurisdiction` and `pack_name`: Canonical pack ID and human-readable edition title.
2. `supported_authorities`: Array of supported authority IDs containing `"default"`.
3. `fire_safety`: Citations and thresholds for `travel_distances`, `compartments`, `staircases`, `fire_lift`, `dry_riser`, and `wet_riser` across all eight `PurposeGroup` keys (`SmallResidential`, `Institutional`, `OtherResidential`, `Office`, `Shop`, `Factory`, `PlaceOfAssembly`, `StorageAndGeneral`).
4. `accessibility`: Citations and positive thresholds for `max_ramp_gradient_denominator`, `min_internal_door_clear_width_mm`, `min_main_entrance_door_clear_width_mm`, `min_corridor_clear_width_mm`, and `min_accessible_toilet_turning_diameter_mm`.
5. `statutory_habitable`: Citations and positive thresholds for `min_natural_lighting_percent`, `min_natural_ventilation_percent`, and `min_ceiling_height_mm_by_purpose` across all eight `PurposeGroup` keys.
6. `local_authority_overlays`: Map from authority slug to `{ "authority_name", "manual_review_clauses" }`. Must contain `"default"`, and every key must appear in `supported_authorities`.

Every threshold must be finite and strictly positive, with `dry_riser.max_topmost_floor_inclusive_m >= dry_riser.min_topmost_floor_exclusive_m`. Every `citation` object requires non-empty `statute`, `clause`, and `edition` fields.

## Adding a Rate Pack

Store regional schedule-of-rates tables in JSON under `data/packs/<country-code>/`. Follow the rate-pack schema used by `iso/generic_si_rates.json`:

1. Top-level metadata: `pack_id`, `edition`, `citation`, and ISO 4217 `currency` code.
2. `region_factors_bps`: Map from region code (must include `"DEFAULT": 10000`) to basis-point multipliers (`10000` = `1.0000x`).
3. `items`: Array of rate entries with `code`, `standard`, `section`, `description`, `unit`, `base_rate_minor` (integer minor currency units), and `citation`.
