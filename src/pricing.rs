use std::path::{Path, PathBuf};

use calamine::{open_workbook_auto, Data, Reader};
use serde::{Deserialize, Serialize};

use crate::i18n::{tr, Lang};

pub const CM_PER_INCH: f64 = 2.54;
pub const FT_PER_METER: f64 = 3.280839895;
pub const SQFT_PER_SQM: f64 = 10.763910417;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PricingMode {
    /// USD per inch (by letter height or max side)
    PerInchUsd,
    /// USD per cm (by letter height or max side)
    PerCmUsd,
    /// USD per foot (LED neon / linear path length)
    PerFootUsd,
    /// USD per meter (LED neon / linear path length)
    PerMeterUsd,
    /// USD per sq ft (UV printed acrylic / flat panel)
    PerSqftUsd,
    /// USD per sq m (UV printed acrylic / flat panel)
    PerSqmUsd,
    /// USD per piece, tiered by total quantity (4ft foldable frames, marquee bulb letters)
    TieredPieceUsd,
    /// Custom unit price in USD
    CustomUsd,
}

impl PricingMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            PricingMode::PerInchUsd => "$/in",
            PricingMode::PerCmUsd => "$/cm",
            PricingMode::PerFootUsd => "$/ft",
            PricingMode::PerMeterUsd => "$/m",
            PricingMode::PerSqftUsd => "$/sq ft",
            PricingMode::PerSqmUsd => "$/sqm",
            PricingMode::TieredPieceUsd => "$/pc (tiered)",
            PricingMode::CustomUsd => "Custom $",
        }
    }

    pub fn is_linear_path(&self) -> bool {
        matches!(self, PricingMode::PerFootUsd | PricingMode::PerMeterUsd)
    }

    pub fn is_per_letter_size(&self) -> bool {
        matches!(self, PricingMode::PerInchUsd | PricingMode::PerCmUsd)
    }

    pub fn from_str_loose(s: &str) -> Self {
        let low = s.trim().to_lowercase();
        if low.contains("piece") || low.contains("/pc") || low.contains("tiered") || low.contains("件") {
            PricingMode::TieredPieceUsd
        } else if low.contains("sqft") || low.contains("sq ft") || low.contains("ft2") || low.contains("ft²") {
            PricingMode::PerSqftUsd
        } else if low.contains("㎡") || low.contains("平") || low.contains("sqm") || low.contains("m2") {
            PricingMode::PerSqmUsd
        } else if low.contains("/ft") || low.contains("foot") || low.contains("feet") {
            PricingMode::PerFootUsd
        } else if low.contains("/m") || low.contains("meter") || low.contains("每米") || low.contains("米") {
            PricingMode::PerMeterUsd
        } else if low.contains("/cm") || low.contains("厘米") {
            PricingMode::PerCmUsd
        } else if low.contains("custom") || low.contains("自定义") {
            PricingMode::CustomUsd
        } else {
            PricingMode::PerInchUsd
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeCalcBasis {
    /// By letter height
    Height,
    /// By max(width, height) — standard sign industry rule
    MaxSide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CustomUnit {
    PerInch,
    PerFoot,
    PerSqft,
    PerCm,
    PerMeter,
    PerSqm,
    PerPiece,
}

impl CustomUnit {
    pub fn label(&self) -> &'static str {
        match self {
            CustomUnit::PerInch => "$/in",
            CustomUnit::PerFoot => "$/ft",
            CustomUnit::PerSqft => "$/sq ft",
            CustomUnit::PerCm => "$/cm",
            CustomUnit::PerMeter => "$/m",
            CustomUnit::PerSqm => "$/sqm",
            CustomUnit::PerPiece => "$/pc",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceTier {
    /// Upper bound (inclusive); None means unlimited (highest tier)
    pub max_val: Option<f64>,
    pub unit_price: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerivativeEntry {
    pub name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub thickness_delta_mm: i32,
    #[serde(default)]
    pub custom_tiers: Option<Vec<PriceTier>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductEntry {
    pub name: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub min_height_mm: Option<f64>,
    #[serde(default)]
    pub max_height_mm: Option<f64>,
    #[serde(default)]
    pub min_stroke_mm: Option<f64>,
    #[serde(default)]
    pub install_methods: String,
    #[serde(default)]
    pub material: String,
    #[serde(default)]
    pub thicknesses: Vec<String>,
    #[serde(default)]
    pub backplates: String,
    pub pricing_mode: PricingMode,
    #[serde(default)]
    pub tiers: Vec<PriceTier>,
    #[serde(default)]
    pub derivatives: Vec<DerivativeEntry>,
    #[serde(default)]
    pub has_control_box_option: bool,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceCatalog {
    pub products: Vec<ProductEntry>,
}

fn tier(max_val: Option<f64>, unit_price: f64) -> PriceTier {
    PriceTier { max_val, unit_price }
}

fn deriv(name: &str, note: &str, delta: i32, custom_tiers: Option<Vec<PriceTier>>) -> DerivativeEntry {
    DerivativeEntry {
        name: name.to_string(),
        note: note.to_string(),
        thickness_delta_mm: delta,
        custom_tiers,
    }
}

fn csv_esc(s: &str) -> String {
    s.replace('"', "\"\"")
}

impl PriceCatalog {
    pub fn catalog_file_path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("price_catalog_global.json")))
            .unwrap_or_else(|| PathBuf::from("price_catalog_global.json"))
    }

    pub fn load_or_default() -> Self {
        if let Ok(text) = std::fs::read_to_string(Self::catalog_file_path()) {
            if let Ok(cat) = serde_json::from_str::<PriceCatalog>(&text) {
                if !cat.products.is_empty() {
                    return cat;
                }
            }
        }
        Self::default_builtin()
    }

    pub fn save_to_disk(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize catalog: {}", e))?;
        std::fs::write(Self::catalog_file_path(), json)
            .map_err(|e| format!("Failed to write catalog file: {}", e))
    }

    pub fn reset_to_default() -> Self {
        let _ = std::fs::remove_file(Self::catalog_file_path());
        Self::default_builtin()
    }

    /// Export standard CSV template (editable in Excel / Google Sheets and re-importable offline)
    pub fn export_csv(&self, path: &Path) -> Result<(), String> {
        let mut out = String::from(
            "\u{FEFF}Product,Category,Variant,Pricing Mode,Max Tier (blank=unlimited),Unit Price (USD),Environment,Min Height (mm),Min Stroke (mm),Depth Options,Material,Mounting,Notes\n",
        );
        for p in &self.products {
            let thicks = p.thicknesses.join("/");
            let min_h = p.min_height_mm.map(|v| format!("{:.0}", v)).unwrap_or_default();
            let min_s = p.min_stroke_mm.map(|v| format!("{:.0}", v)).unwrap_or_default();

            let derivs: Vec<DerivativeEntry> = if p.derivatives.is_empty() {
                vec![deriv("Standard", "", 0, None)]
            } else {
                p.derivatives.clone()
            };

            for d in &derivs {
                let active_tiers = d.custom_tiers.as_deref().unwrap_or(&p.tiers);
                if active_tiers.is_empty() {
                    out.push_str(&format!(
                        "\"{}\",\"{}\",\"{}\",\"{}\",\"\",0,\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",\"{}\"\n",
                        csv_esc(&p.name),
                        csv_esc(&p.group),
                        csv_esc(&d.name),
                        csv_esc(p.pricing_mode.as_str()),
                        csv_esc(&p.environment),
                        min_h,
                        min_s,
                        csv_esc(&thicks),
                        csv_esc(&p.material),
                        csv_esc(&p.install_methods),
                        csv_esc(&p.notes)
                    ));
                } else {
                    for t in active_tiers {
                        let max_s = t.max_val.map(|v| format!("{:.1}", v)).unwrap_or_default();
                        out.push_str(&format!(
                            "\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",{:.2},\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",\"{}\"\n",
                            csv_esc(&p.name),
                            csv_esc(&p.group),
                            csv_esc(&d.name),
                            csv_esc(p.pricing_mode.as_str()),
                            max_s,
                            t.unit_price,
                            csv_esc(&p.environment),
                            min_h,
                            min_s,
                            csv_esc(&thicks),
                            csv_esc(&p.material),
                            csv_esc(&p.install_methods),
                            csv_esc(&p.notes)
                        ));
                    }
                }
            }
        }
        std::fs::write(path, out).map_err(|e| format!("Failed to save CSV: {}", e))
    }

    /// Offline import for standard CSV / Excel price catalog (supports both EN and CN standard headers)
    pub fn import_standard_file(path: &Path) -> Result<Self, String> {
        let rows = read_spreadsheet_rows(path)?;
        if rows.len() < 2 {
            return Err("Spreadsheet is empty or has too few rows".to_string());
        }
        let header = &rows[0];
        let has_en_header = header.iter().any(|c| c.to_lowercase().contains("product"))
            && header.iter().any(|c| c.to_lowercase().contains("price"));
        let has_cn_header = header.iter().any(|c| c.contains("款式"))
            && header.iter().any(|c| c.contains("单价"));
        if !has_en_header && !has_cn_header {
            return Err("NOT_STANDARD_TEMPLATE".to_string());
        }

        let mut products: Vec<ProductEntry> = Vec::new();
        for row in rows.iter().skip(1) {
            let get = |i: usize| row.get(i).map(|s| s.trim()).unwrap_or("");
            let name = get(0);
            if name.is_empty() {
                continue;
            }
            let group = if get(1).is_empty() { "Imported" } else { get(1) };
            let deriv_name = if get(2).is_empty() { "Standard" } else { get(2) };
            let mode = PricingMode::from_str_loose(get(3));
            let max_val = get(4).parse::<f64>().ok();
            let unit_price = get(5).parse::<f64>().unwrap_or(0.0);
            let env = get(6);
            let min_h = get(7).parse::<f64>().ok();
            let min_s = get(8).parse::<f64>().ok();
            let thicks: Vec<String> = if get(9).is_empty() {
                vec!["Standard".to_string()]
            } else {
                get(9)
                    .split('/')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
            let material = get(10);
            let install = get(11);
            let notes = get(12);

            let prod = if let Some(existing) = products.iter_mut().find(|p| p.name == name) {
                existing
            } else {
                let low_name = name.to_lowercase();
                products.push(ProductEntry {
                    name: name.to_string(),
                    group: group.to_string(),
                    environment: env.to_string(),
                    min_height_mm: min_h,
                    max_height_mm: None,
                    min_stroke_mm: min_s,
                    install_methods: install.to_string(),
                    material: material.to_string(),
                    thicknesses: thicks,
                    backplates: String::new(),
                    pricing_mode: mode,
                    tiers: Vec::new(),
                    derivatives: Vec::new(),
                    has_control_box_option: low_name.contains("foldable") || name.contains("折叠框架"),
                    notes: notes.to_string(),
                });
                products.last_mut().unwrap()
            };

            let d = if let Some(ed) = prod.derivatives.iter_mut().find(|d| d.name == deriv_name) {
                ed
            } else {
                prod.derivatives.push(DerivativeEntry {
                    name: deriv_name.to_string(),
                    note: String::new(),
                    thickness_delta_mm: 0,
                    custom_tiers: Some(Vec::new()),
                });
                prod.derivatives.last_mut().unwrap()
            };

            if unit_price > 0.0 || mode == PricingMode::CustomUsd {
                if let Some(ref mut ct) = d.custom_tiers {
                    ct.push(PriceTier { max_val, unit_price });
                }
            }
        }

        if products.is_empty() {
            return Err("No valid products found in spreadsheet".to_string());
        }
        Ok(PriceCatalog { products })
    }

    /// Built-in Global USD Sign & Channel Letter Catalog
    pub fn default_builtin() -> Self {
        let s = |x: &str| x.to_string();
        let sv = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        Self {
            products: vec![
                ProductEntry {
                    name: s("Front-Lit Channel Letters"),
                    group: s("Channel Letters ($/in)"),
                    environment: s("Outdoor / Indoor"),
                    min_height_mm: Some(100.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(20.0),
                    install_methods: s("Flush mount, stud mount, raceway, silicone"),
                    material: s("Acrylic face, stainless steel return, aluminum/PVC back, LED modules"),
                    thicknesses: sv(&["40mm (1.6\")", "50mm (2\")", "60mm (2.4\")", "80mm (3.1\")", "100mm (4\")", "120mm (4.7\")"]),
                    backplates: s("Raceway / Aluminum panel / Acrylic backer"),
                    pricing_mode: PricingMode::PerInchUsd,
                    tiers: vec![tier(Some(20.0), 2.50), tier(None, 3.00)],
                    derivatives: vec![
                        deriv("Standard Front-Lit", "", 0, None),
                        deriv("Perforated Side Return", "", 0, None),
                        deriv("Front & Back Lit (Dual-Lit)", "Depth +10mm", 10, None),
                        deriv("Trim-Cap / Box Style", "", 0, None),
                        deriv("Perforated Side + Dual-Lit", "Depth +10mm", 10, None),
                        deriv("Day/Night Perforated Acrylic", "", 0, None),
                        deriv("UV Printed Face", "", 0, None),
                        deriv("Translucent Vinyl Face", "", 0, None),
                        deriv("RGB Color-Changing", "", 0, None),
                        deriv("RGB + Dual-Lit", "Depth +10mm", 10, None),
                        deriv("RGB + Dual-Lit + Perforated Side", "Depth +10mm", 10, None),
                    ],
                    has_control_box_option: false,
                    notes: s("4\"-20\": $2.50/in; >20\": $3.00/in (edit via CSV/Excel anytime)"),
                },
                ProductEntry {
                    name: s("Halo-Lit / Backlit Channel Letters"),
                    group: s("Channel Letters ($/in)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(50.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(12.0),
                    install_methods: s("Stand-off studs, flush mount, raceway, silicone"),
                    material: s("Stainless steel shell + 10mm acrylic diffuser back, LED strip"),
                    thicknesses: sv(&["20+10mm", "30+10mm", "40+10mm", "50+10mm", "60+10mm"]),
                    backplates: s("Aluminum panel / Acrylic backer"),
                    pricing_mode: PricingMode::PerInchUsd,
                    tiers: vec![tier(Some(20.0), 3.40), tier(None, 3.80)],
                    derivatives: vec![
                        deriv("Standard Halo-Lit", "≤20\": $3.40/in, >20\": $3.80/in", 0, None),
                        deriv("RGB Halo-Lit", "", 0, None),
                        deriv("UV Printed Stainless Face", "", 0, None),
                        deriv("Open-Back Halo", "Depth -10mm, $2.50/in", -10, Some(vec![tier(None, 2.50)])),
                        deriv("Reverse-Mounted Backlit", "$3.80/in", 0, Some(vec![tier(None, 3.80)])),
                    ],
                    has_control_box_option: false,
                    notes: s("≤20\": $3.40/in; >20\": $3.80/in; Open-back: $2.50/in"),
                },
                ProductEntry {
                    name: s("Non-Lit Fabricated Metal Letters"),
                    group: s("Channel Letters ($/in)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(50.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(10.0),
                    install_methods: s("Stud mount, keyhole mount, flush mount, silicone"),
                    material: s("Brushed/Mirror Stainless (Silver/Gold/Rose Gold/Black Titanium) or painted"),
                    thicknesses: sv(&["20mm (0.8\")", "30mm (1.2\")", "40mm (1.6\")", "Custom"]),
                    backplates: s("Aluminum panel / Acrylic backer"),
                    pricing_mode: PricingMode::PerInchUsd,
                    tiers: vec![tier(Some(20.0), 2.10), tier(None, 2.50)],
                    derivatives: vec![
                        deriv("Standard Fabricated Metal", "", 0, None),
                        deriv("Double-Sided Welded", "", 0, None),
                        deriv("3-5mm Solid Laser-Cut Metal", "", 0, None),
                    ],
                    has_control_box_option: false,
                    notes: s("≤20\": $2.10/in; >20\": $2.50/in"),
                },
                ProductEntry {
                    name: s("Mini Acrylic LED Letters"),
                    group: s("Channel Letters ($/in)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(30.0),
                    max_height_mm: Some(1000.0),
                    min_stroke_mm: Some(15.0),
                    install_methods: s("Threaded studs, plastic clips, silicone"),
                    material: s("20mm CNC-carved acrylic face, 5mm acrylic back, internal LED"),
                    thicknesses: sv(&["25mm (1\")"]),
                    backplates: s("Aluminum / Acrylic / Raceway"),
                    pricing_mode: PricingMode::PerInchUsd,
                    tiers: vec![tier(Some(12.0), 2.50), tier(Some(16.0), 3.00), tier(None, 3.80)],
                    derivatives: vec![
                        deriv("Standard Mini Acrylic", "", 0, None),
                        deriv("UV Printed Face", "", 0, None),
                        deriv("Stainless Steel Face Cap", "", 0, None),
                        deriv("Black Acrylic Face Cap", "", 0, None),
                        deriv("Opaque Face & Side (Halo Only)", "", 0, None),
                        deriv("Front-Lit Only", "", 0, None),
                        deriv("Back-Lit Only", "", 0, None),
                        deriv("RGB", "", 0, None),
                        deriv("Straight-Edge Mini Letter", "", 0, None),
                        deriv("With Metal Backplate", "", 0, None),
                    ],
                    has_control_box_option: false,
                    notes: s("≤12\": $2.50/in; 12\"-16\": $3.00/in; >16\": $3.80/in"),
                },
                ProductEntry {
                    name: s("Trimless Channel Letters"),
                    group: s("Channel Letters ($/in)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(100.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(40.0),
                    install_methods: s("Flush mount, stud mount, side-screw backplate, silicone"),
                    material: s("Acrylic face, aluminum coil return, PVC backplate, LED strip"),
                    thicknesses: sv(&["40mm (1.6\")", "60mm (2.4\")", "80mm (3.1\")"]),
                    backplates: s("Aluminum panel / Acrylic backer"),
                    pricing_mode: PricingMode::PerInchUsd,
                    tiers: vec![tier(Some(20.0), 2.10), tier(None, 2.50)],
                    derivatives: vec![
                        deriv("Standard Trimless", "", 0, None),
                        deriv("UV Printed Face", "", 0, None),
                        deriv("Front & Back Lit", "", 0, None),
                        deriv("RGB", "", 0, None),
                    ],
                    has_control_box_option: false,
                    notes: s("≤20\": $2.10/in; >20\": $2.50/in"),
                },
                ProductEntry {
                    name: s("Full-Lit Acrylic Channel Letters"),
                    group: s("Channel Letters ($/in)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(200.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(30.0),
                    install_methods: s("Stud mount, side-screw backplate, silicone"),
                    material: s("Acrylic face + acrylic side return, PVC back, LED strip"),
                    thicknesses: sv(&["40mm (1.6\")", "60mm (2.4\")", "80mm (3.1\")"]),
                    backplates: s("Aluminum / Raceway"),
                    pricing_mode: PricingMode::PerInchUsd,
                    tiers: vec![tier(None, 2.75)],
                    derivatives: vec![
                        deriv("Standard Full-Lit", "", 0, None),
                        deriv("RGB", "", 0, None),
                    ],
                    has_control_box_option: false,
                    notes: s("Flat rate: $2.75/in"),
                },
                ProductEntry {
                    name: s("LED Neon Sign"),
                    group: s("Linear / Area Signs ($/ft, $/sq ft)"),
                    environment: s("Indoor (Outdoor IP67 optional)"),
                    min_height_mm: None,
                    max_height_mm: Some(1500.0),
                    min_stroke_mm: None,
                    install_methods: s("Standoff screws, hanging chain, wall mount"),
                    material: s("Clear or black acrylic backing + silicone LED neon flex"),
                    thicknesses: sv(&["Standard 6mm/8mm"]),
                    backplates: s("Cut-to-shape or rectangular acrylic backer"),
                    pricing_mode: PricingMode::PerFootUsd,
                    tiers: vec![tier(None, 4.50)],
                    derivatives: vec![
                        deriv("Indoor Single Color ($4.50/ft)", "Standard indoor", 0, Some(vec![tier(None, 4.50)])),
                        deriv("Outdoor Waterproof IP67 ($6.50/ft)", "Weatherproof", 0, Some(vec![tier(None, 6.50)])),
                        deriv("RGB Color-Changing ($9.00/ft)", "Multi-color RGB", 0, Some(vec![tier(None, 9.00)])),
                        deriv("Metal-Channel Framed Neon (Indoor)", "", 0, Some(vec![tier(None, 4.50)])),
                        deriv("Faux Neon Acrylic (Indoor)", "", 0, Some(vec![tier(None, 4.50)])),
                    ],
                    has_control_box_option: false,
                    notes: s("Priced by LED path length ($/ft). Split recommended if segment > 59\" (150cm)"),
                },
                ProductEntry {
                    name: s("5mm Translucent White Acrylic (UV Print)"),
                    group: s("Linear / Area Signs ($/ft, $/sq ft)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: None,
                    max_height_mm: None,
                    min_stroke_mm: None,
                    install_methods: s("Standoffs, silicone, frame mount"),
                    material: s("5mm translucent white acrylic, Color-White-Color UV print"),
                    thicknesses: sv(&["5mm"]),
                    backplates: s("None / Frame"),
                    pricing_mode: PricingMode::PerSqftUsd,
                    tiers: vec![tier(None, 7.50)],
                    derivatives: vec![deriv("C-W-C UV Print ($7.50/sq ft)", "", 0, None)],
                    has_control_box_option: false,
                    notes: s("Priced by actual area: $7.50/sq ft"),
                },
                ProductEntry {
                    name: s("4ft Foldable Frame Letters / Numbers"),
                    group: s("4ft Marquee & Frames (Tiered USD/pc)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: None,
                    max_height_mm: None,
                    min_stroke_mm: None,
                    install_methods: s("Freestanding foldable metal frame"),
                    material: s("Foldable metal frame, Single-Color or RGB LED"),
                    thicknesses: sv(&["4ft Standard"]),
                    backplates: s("Integrated base"),
                    pricing_mode: PricingMode::TieredPieceUsd,
                    tiers: vec![
                        tier(Some(1.0), 155.0),
                        tier(Some(2.0), 148.0),
                        tier(Some(3.0), 140.0),
                        tier(Some(4.0), 130.0),
                        tier(Some(5.0), 125.0),
                        tier(None, 105.0),
                    ],
                    derivatives: vec![
                        deriv("Single Color", "1pc $155 ~ 6+ pcs $105", 0, None),
                        deriv(
                            "RGB",
                            "1pc $165 ~ 6+ pcs $114",
                            0,
                            Some(vec![
                                tier(Some(1.0), 165.0),
                                tier(Some(2.0), 160.0),
                                tier(Some(3.0), 152.0),
                                tier(Some(4.0), 140.0),
                                tier(Some(5.0), 135.0),
                                tier(None, 114.0),
                            ]),
                        ),
                    ],
                    has_control_box_option: true,
                    notes: s("Control box $100/unit (1 box controls up to 6 letters)"),
                },
                ProductEntry {
                    name: s("4ft Marquee Bulb Letters (20cm / 8\" Deep)"),
                    group: s("4ft Marquee & Frames (Tiered USD/pc)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(300.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(50.0),
                    install_methods: s("Freestanding / Bracket / Stud mount"),
                    material: s("Galvanized steel + PVC/steel back, 12V/24V marquee bulbs"),
                    thicknesses: sv(&["200mm (8\")"]),
                    backplates: s("Freestanding"),
                    pricing_mode: PricingMode::TieredPieceUsd,
                    tiers: vec![
                        tier(Some(1.0), 185.0),
                        tier(Some(2.0), 170.0),
                        tier(Some(5.0), 165.0),
                        tier(Some(10.0), 160.0),
                        tier(Some(20.0), 155.0),
                        tier(Some(30.0), 145.0),
                        tier(Some(50.0), 135.0),
                        tier(None, 130.0),
                    ],
                    derivatives: vec![
                        deriv("Full-Color RGB", "Incl. wood crate, controller, PSU, remote, APP, plug", 0, None),
                        deriv(
                            "Single Color",
                            "Incl. wood crate, PSU, plug",
                            0,
                            Some(vec![
                                tier(Some(1.0), 150.0),
                                tier(Some(2.0), 145.0),
                                tier(Some(5.0), 140.0),
                                tier(Some(10.0), 135.0),
                                tier(Some(20.0), 130.0),
                                tier(Some(30.0), 125.0),
                                tier(Some(50.0), 120.0),
                                tier(None, 115.0),
                            ]),
                        ),
                    ],
                    has_control_box_option: false,
                    notes: s("Tiered wholesale pricing by total quantity (USD/pc)"),
                },
                ProductEntry {
                    name: s("4ft Marquee Bulb Letters (15cm / 6\" Deep)"),
                    group: s("4ft Marquee & Frames (Tiered USD/pc)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(300.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(50.0),
                    install_methods: s("Freestanding with support foot"),
                    material: s("Galvanized steel + PVC/steel back, 12V/24V marquee bulbs"),
                    thicknesses: sv(&["150mm (6\")"]),
                    backplates: s("Freestanding + support foot"),
                    pricing_mode: PricingMode::TieredPieceUsd,
                    tiers: vec![
                        tier(Some(1.0), 170.0),
                        tier(Some(2.0), 160.0),
                        tier(Some(5.0), 155.0),
                        tier(Some(10.0), 150.0),
                        tier(Some(20.0), 145.0),
                        tier(Some(30.0), 140.0),
                        tier(Some(50.0), 135.0),
                        tier(None, 130.0),
                    ],
                    derivatives: vec![
                        deriv("Full-Color RGB", "Incl. wood crate, controller, PSU, remote, APP, plug, foot", 0, None),
                        deriv(
                            "Single Color",
                            "Incl. wood crate, PSU, plug, foot",
                            0,
                            Some(vec![
                                tier(Some(1.0), 145.0),
                                tier(Some(2.0), 137.0),
                                tier(Some(5.0), 132.0),
                                tier(Some(10.0), 127.0),
                                tier(Some(20.0), 122.0),
                                tier(Some(30.0), 117.0),
                                tier(Some(50.0), 112.0),
                                tier(None, 108.0),
                            ]),
                        ),
                    ],
                    has_control_box_option: false,
                    notes: s("Tiered wholesale pricing by total quantity (USD/pc)"),
                },
                ProductEntry {
                    name: s("4ft Marquee Bulb Letters (10cm / 4\" Deep)"),
                    group: s("4ft Marquee & Frames (Tiered USD/pc)"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(300.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(50.0),
                    install_methods: s("Freestanding with support foot"),
                    material: s("Galvanized steel + PVC/steel back, 12V/24V marquee bulbs"),
                    thicknesses: sv(&["100mm (4\")"]),
                    backplates: s("Freestanding + support foot"),
                    pricing_mode: PricingMode::TieredPieceUsd,
                    tiers: vec![
                        tier(Some(1.0), 165.0),
                        tier(Some(2.0), 155.0),
                        tier(Some(5.0), 150.0),
                        tier(Some(10.0), 145.0),
                        tier(Some(20.0), 140.0),
                        tier(Some(30.0), 135.0),
                        tier(Some(50.0), 130.0),
                        tier(None, 125.0),
                    ],
                    derivatives: vec![
                        deriv("Full-Color RGB", "Incl. wood crate, controller, PSU, remote, APP, plug, foot", 0, None),
                        deriv(
                            "Single Color",
                            "Incl. wood crate, PSU, plug, foot",
                            0,
                            Some(vec![
                                tier(Some(1.0), 140.0),
                                tier(Some(2.0), 132.0),
                                tier(Some(5.0), 127.0),
                                tier(Some(10.0), 122.0),
                                tier(Some(20.0), 117.0),
                                tier(Some(30.0), 115.0),
                                tier(Some(50.0), 110.0),
                                tier(None, 105.0),
                            ]),
                        ),
                    ],
                    has_control_box_option: false,
                    notes: s("Tiered wholesale pricing by total quantity (USD/pc)"),
                },
                ProductEntry {
                    name: s("Flat-Cut Acrylic Letters"),
                    group: s("Custom Price Styles"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(10.0),
                    max_height_mm: None,
                    min_stroke_mm: None,
                    install_methods: s("Standoffs, VHB tape, silicone"),
                    material: s("Cast Acrylic"),
                    thicknesses: sv(&["3mm-30mm (1/8\"-1.2\")"]),
                    backplates: s("Acrylic backer"),
                    pricing_mode: PricingMode::CustomUsd,
                    tiers: Vec::new(),
                    derivatives: vec![deriv("Custom Unit Price", "", 0, None)],
                    has_control_box_option: false,
                    notes: s("Enter your custom USD unit price"),
                },
                ProductEntry {
                    name: s("PVC / Sintra Letters"),
                    group: s("Custom Price Styles"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(40.0),
                    max_height_mm: None,
                    min_stroke_mm: None,
                    install_methods: s("Stud mount, VHB tape, silicone"),
                    material: s("Expanded PVC / Sintra"),
                    thicknesses: sv(&["5mm-30mm"]),
                    backplates: s("Acrylic backer"),
                    pricing_mode: PricingMode::CustomUsd,
                    tiers: Vec::new(),
                    derivatives: vec![deriv("Custom Unit Price", "", 0, None)],
                    has_control_box_option: false,
                    notes: s("Enter your custom USD unit price"),
                },
                ProductEntry {
                    name: s("Liquid Acrylic / Epoxy Letters"),
                    group: s("Custom Price Styles"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(100.0),
                    max_height_mm: None,
                    min_stroke_mm: Some(40.0),
                    install_methods: s("Stud mount, silicone"),
                    material: s("Poured liquid acrylic face, aluminum return, PVC back"),
                    thicknesses: sv(&["40mm", "60mm", "80mm"]),
                    backplates: s("Aluminum / Acrylic"),
                    pricing_mode: PricingMode::CustomUsd,
                    tiers: Vec::new(),
                    derivatives: vec![deriv("Custom Unit Price", "", 0, None)],
                    has_control_box_option: false,
                    notes: s("Specialty style — enter custom USD unit price"),
                },
                ProductEntry {
                    name: s("Resin LED Letters"),
                    group: s("Custom Price Styles"),
                    environment: s("Indoor Only"),
                    min_height_mm: Some(30.0),
                    max_height_mm: Some(600.0),
                    min_stroke_mm: Some(20.0),
                    install_methods: s("Stud mount, silicone"),
                    material: s("Poured resin face, stainless steel return & back"),
                    thicknesses: sv(&["20mm", "30mm", "40mm"]),
                    backplates: s("Aluminum / Acrylic"),
                    pricing_mode: PricingMode::CustomUsd,
                    tiers: Vec::new(),
                    derivatives: vec![deriv("Custom Unit Price", "", 0, None)],
                    has_control_box_option: false,
                    notes: s("Indoor recommended, max 24\" (600mm)"),
                },
                ProductEntry {
                    name: s("3D Printed Channel Letters"),
                    group: s("Custom Price Styles"),
                    environment: s("Indoor / Outdoor"),
                    min_height_mm: Some(30.0),
                    max_height_mm: Some(1000.0),
                    min_stroke_mm: Some(20.0),
                    install_methods: s("Stud mount, silicone"),
                    material: s("Acrylic face, 3D-printed translucent return, PVC back"),
                    thicknesses: sv(&["20mm", "30mm", "40mm"]),
                    backplates: s("Aluminum / Acrylic"),
                    pricing_mode: PricingMode::CustomUsd,
                    tiers: Vec::new(),
                    derivatives: vec![deriv("Custom Unit Price", "", 0, None)],
                    has_control_box_option: false,
                    notes: s("Min 1.2\" (30mm), max 39\" (1000mm)"),
                },
            ],
        }
    }
}

/// Read any .xlsx / .xls / .csv spreadsheet as plain text (multi-sheet supported)
pub fn read_spreadsheet_as_text(path: &Path) -> Result<String, String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext == "csv" || ext == "txt" {
        let content = std::fs::read_to_string(path).map_err(|e| format!("Failed to read CSV: {}", e))?;
        return Ok(content);
    }
    let mut wb = open_workbook_auto(path).map_err(|e| format!("Failed to open Excel file: {}", e))?;
    let sheet_names = wb.sheet_names().to_vec();
    let mut out = String::new();
    for sname in sheet_names {
        if let Ok(range) = wb.worksheet_range(&sname) {
            out.push_str(&format!("=== Sheet: {} ===\n", sname));
            for row in range.rows() {
                let cells: Vec<String> = row.iter().map(cell_to_string).collect();
                if cells.iter().any(|c| !c.trim().is_empty()) {
                    out.push_str(&cells.join(","));
                    out.push('\n');
                }
            }
        }
    }
    if out.trim().is_empty() {
        return Err("No readable text found in Excel workbook".to_string());
    }
    Ok(out)
}

fn read_spreadsheet_rows(path: &Path) -> Result<Vec<Vec<String>>, String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext == "csv" || ext == "txt" {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("Failed to read CSV: {}", e))?;
        let text = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
        let mut rows = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            rows.push(parse_csv_line(line));
        }
        return Ok(rows);
    }
    let mut wb = open_workbook_auto(path).map_err(|e| format!("Failed to open Excel file: {}", e))?;
    let first = wb
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| "Excel file contains no worksheets".to_string())?;
    let range = wb
        .worksheet_range(&first)
        .map_err(|e| format!("Failed to read worksheet: {}", e))?;
    let mut rows = Vec::new();
    for r in range.rows() {
        let vals: Vec<String> = r.iter().map(cell_to_string).collect();
        if vals.iter().any(|c| !c.trim().is_empty()) {
            rows.push(vals);
        }
    }
    Ok(rows)
}

fn cell_to_string(c: &Data) -> String {
    match c {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().to_string(),
        Data::Float(f) => {
            if (f.fract()).abs() < 1e-6 {
                format!("{:.0}", f)
            } else {
                format!("{}", f)
            }
        }
        Data::Int(i) => i.to_string(),
        Data::Bool(b) => b.to_string(),
        Data::Error(_) => String::new(),
        Data::DateTime(dt) => dt.to_string(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
    }
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur);
    cells
}

pub fn lookup_tier_price(tiers: &[PriceTier], val: f64) -> f64 {
    if tiers.is_empty() {
        return 0.0;
    }
    for t in tiers {
        match t.max_val {
            Some(max_v) if val <= max_v => return t.unit_price,
            None => return t.unit_price,
            _ => {}
        }
    }
    tiers.last().map(|t| t.unit_price).unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub struct QuoteItemInput {
    pub label: String,
    pub enabled: bool,
    pub width_cm: f64,
    pub height_cm: f64,
    pub path_length_m: f64,
    pub quantity: usize,
    pub product_override: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct QuoteLineResult {
    pub label: String,
    pub metric_text: String,
    pub unit_price_text: String,
    pub subtotal_usd: f64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct QuoteSummary {
    pub lines: Vec<QuoteLineResult>,
    pub extra_note: Option<String>,
    pub extra_usd: f64,
    pub total_usd: f64,
    pub global_warnings: Vec<String>,
    pub active_count: usize,
}

pub struct QuoteParams<'a> {
    pub catalog: &'a PriceCatalog,
    pub product: &'a ProductEntry,
    pub derivative_idx: usize,
    pub size_basis: SizeCalcBasis,
    pub include_control_box: bool,
    pub custom_unit: CustomUnit,
    pub custom_unit_price_usd: f64,
    pub price_multiplier: f64,
    pub power_supply_usd: f64,
    /// Optional minimum billable size in cm (0.0 = disabled)
    pub min_billable_cm: f64,
    pub use_imperial: bool,
    pub lang: Lang,
}

pub fn calculate_quote(items: &[QuoteItemInput], params: &QuoteParams<'_>) -> QuoteSummary {
    let spec = params.product;
    let mult = params.price_multiplier.max(0.0);
    let lang = params.lang;

    let active_tiers: &[PriceTier] = spec
        .derivatives
        .get(params.derivative_idx)
        .and_then(|d| d.custom_tiers.as_deref())
        .filter(|t| !t.is_empty())
        .unwrap_or(&spec.tiers);

    let mut lines = Vec::new();
    let mut global_warnings = Vec::new();
    let mut total_usd = 0.0;
    let mut extra_note = None;
    let mut extra_usd = 0.0;

    let active_qty: usize = items
        .iter()
        .filter(|it| it.enabled)
        .map(|it| it.quantity.max(1))
        .sum();

    for it in items.iter().filter(|it| it.enabled) {
        let qty = it.quantity.max(1);
        let raw_size_cm = match params.size_basis {
            SizeCalcBasis::Height => it.height_cm,
            SizeCalcBasis::MaxSide => it.width_cm.max(it.height_cm),
        };
        let size_cm = if params.min_billable_cm > 0.0 && raw_size_cm > 0.0 {
            raw_size_cm.max(params.min_billable_cm)
        } else {
            raw_size_cm
        };
        let size_in = size_cm / CM_PER_INCH;
        let path_ft = it.path_length_m * FT_PER_METER;
        let area_sqm = (it.width_cm / 100.0) * (it.height_cm / 100.0);
        let area_sqft = area_sqm * SQFT_PER_SQM;

        let (item_spec, item_tiers, override_tag): (&ProductEntry, &[PriceTier], Option<&str>) =
            if let Some(pidx) = it.product_override {
                if let Some(ov_spec) = params.catalog.products.get(pidx) {
                    let t = ov_spec
                        .derivatives
                        .first()
                        .and_then(|d| d.custom_tiers.as_deref())
                        .filter(|t| !t.is_empty())
                        .unwrap_or(&ov_spec.tiers);
                    (ov_spec, t, Some(ov_spec.name.as_str()))
                } else {
                    (spec, active_tiers, None)
                }
            } else {
                (spec, active_tiers, None)
            };

        let mut warnings = Vec::new();
        if let Some(min_mm) = item_spec.min_height_mm {
            let min_cm = min_mm / 10.0;
            if it.height_cm > 0.0 && it.height_cm < min_cm {
                if params.use_imperial {
                    warnings.push(if lang.is_en() {
                        format!(
                            "Height {:.1}\" < min {:.1}\"",
                            it.height_cm / CM_PER_INCH,
                            min_cm / CM_PER_INCH
                        )
                    } else {
                        format!(
                            "高度 {:.1}\" < 最小要求 {:.1}\"",
                            it.height_cm / CM_PER_INCH,
                            min_cm / CM_PER_INCH
                        )
                    });
                } else {
                    warnings.push(if lang.is_en() {
                        format!("Height {:.1} cm < min {:.1} cm", it.height_cm, min_cm)
                    } else {
                        format!("高度 {:.1}cm < 最小要求 {:.1}cm", it.height_cm, min_cm)
                    });
                }
            }
        }
        if let Some(max_mm) = item_spec.max_height_mm {
            let max_cm = max_mm / 10.0;
            if it.height_cm.max(it.width_cm) > max_cm {
                if item_spec.pricing_mode.is_linear_path() {
                    warnings.push(if params.use_imperial {
                        if lang.is_en() {
                            format!("Over {:.0}\" — split section recommended", max_cm / CM_PER_INCH)
                        } else {
                            format!("超过 {:.0}\" 建议断开制作", max_cm / CM_PER_INCH)
                        }
                    } else if lang.is_en() {
                        format!("Over {:.0} cm — split section recommended", max_cm)
                    } else {
                        format!("超过 {:.0}cm 建议断开制作", max_cm)
                    });
                } else {
                    warnings.push(if params.use_imperial {
                        if lang.is_en() {
                            format!("Exceeds recommended max {:.0}\"", max_cm / CM_PER_INCH)
                        } else {
                            format!("尺寸超过建议上限 {:.0}\"", max_cm / CM_PER_INCH)
                        }
                    } else if lang.is_en() {
                        format!("Exceeds recommended max {:.0} cm", max_cm)
                    } else {
                        format!("尺寸超过建议上限 {:.0}cm", max_cm)
                    });
                }
            }
        }

        let (metric_text, mut unit_price_text, line_usd) = match item_spec.pricing_mode {
            PricingMode::PerInchUsd => {
                let up = lookup_tier_price(item_tiers, size_in) * mult;
                let usd = size_in * up * (qty as f64);
                (
                    format!("{:.1}\" × {}", size_in, qty),
                    format!("${:.2}/in", up),
                    usd,
                )
            }
            PricingMode::PerCmUsd => {
                let up = lookup_tier_price(item_tiers, size_cm) * mult;
                let usd = size_cm * up * (qty as f64);
                (
                    format!("{:.1} cm × {}", size_cm, qty),
                    format!("${:.2}/cm", up),
                    usd,
                )
            }
            PricingMode::PerFootUsd => {
                let up = lookup_tier_price(item_tiers, path_ft) * mult;
                let usd = path_ft * up * (qty as f64);
                (
                    format!("{:.2} ft × {}", path_ft, qty),
                    format!("${:.2}/ft", up),
                    usd,
                )
            }
            PricingMode::PerMeterUsd => {
                let up = lookup_tier_price(item_tiers, it.path_length_m) * mult;
                let usd = it.path_length_m * up * (qty as f64);
                (
                    format!("{:.2} m × {}", it.path_length_m, qty),
                    format!("${:.2}/m", up),
                    usd,
                )
            }
            PricingMode::PerSqftUsd => {
                let up = lookup_tier_price(item_tiers, area_sqft) * mult;
                let usd = area_sqft * up * (qty as f64);
                (
                    format!("{:.2} sq ft × {}", area_sqft, qty),
                    format!("${:.2}/sq ft", up),
                    usd,
                )
            }
            PricingMode::PerSqmUsd => {
                let up = lookup_tier_price(item_tiers, area_sqm) * mult;
                let usd = area_sqm * up * (qty as f64);
                (
                    format!("{:.3} sqm × {}", area_sqm, qty),
                    format!("${:.2}/sqm", up),
                    usd,
                )
            }
            PricingMode::TieredPieceUsd => {
                let up_usd = lookup_tier_price(item_tiers, active_qty as f64) * mult;
                let usd = up_usd * (qty as f64);
                let metric = if lang.is_en() {
                    format!("{} pc ({} total tier)", qty, active_qty)
                } else {
                    format!("{} 件 (按总{}件阶梯)", qty, active_qty)
                };
                (metric, format!("${:.2}/pc", up_usd), usd)
            }
            PricingMode::CustomUsd => {
                let up = params.custom_unit_price_usd * mult;
                let (metric_val, metric_str) = match params.custom_unit {
                    CustomUnit::PerInch => (size_in, format!("{:.1}\" × {}", size_in, qty)),
                    CustomUnit::PerFoot => (path_ft, format!("{:.2} ft × {}", path_ft, qty)),
                    CustomUnit::PerSqft => (area_sqft, format!("{:.2} sq ft × {}", area_sqft, qty)),
                    CustomUnit::PerCm => (size_cm, format!("{:.1} cm × {}", size_cm, qty)),
                    CustomUnit::PerMeter => (it.path_length_m, format!("{:.2} m × {}", it.path_length_m, qty)),
                    CustomUnit::PerSqm => (area_sqm, format!("{:.3} sqm × {}", area_sqm, qty)),
                    CustomUnit::PerPiece => (1.0, format!("{} pc", qty)),
                };
                let usd = metric_val * up * (qty as f64);
                (
                    metric_str,
                    format!("${:.2} {}", up, params.custom_unit.label()),
                    usd,
                )
            }
        };
        if let Some(tag) = override_tag {
            unit_price_text = format!("[{}] {}", tag, unit_price_text);
        }

        total_usd += line_usd;

        lines.push(QuoteLineResult {
            label: it.label.clone(),
            metric_text,
            unit_price_text,
            subtotal_usd: line_usd,
            warnings,
        });
    }

    // 4ft foldable frame control box ($100/unit, 1 per 6 letters)
    if spec.has_control_box_option && params.include_control_box && active_qty > 0 {
        let box_count = (active_qty + 5) / 6;
        let box_usd = (box_count as f64) * 100.0 * mult;
        extra_usd += box_usd;
        total_usd += box_usd;
        extra_note = Some(if lang.is_en() {
            format!("Control Box × {} ($100/unit, 1 per 6 letters)", box_count)
        } else {
            format!("配套控制盒 × {} 个 ($100/个，每6字配1个)", box_count)
        });
    }

    // Fixed power supply / add-on fee (USD)
    if params.power_supply_usd > 0.0 && active_qty > 0 {
        let ps_usd = params.power_supply_usd;
        extra_usd += ps_usd;
        total_usd += ps_usd;
        let ps_text = if lang.is_en() {
            format!("Power Supply / Add-on (${:.0})", ps_usd)
        } else {
            format!("电源/附加费 (${:.0})", ps_usd)
        };
        extra_note = Some(match extra_note {
            Some(prev) => format!("{} + {}", prev, ps_text),
            None => ps_text,
        });
    }

    if let Some(stroke_mm) = spec.min_stroke_mm {
        let warn = if params.use_imperial {
            if lang.is_en() {
                format!(
                    "Fabrication Note: {} requires min stroke width ≥ {:.2}\" ({:.0} mm)",
                    spec.name,
                    stroke_mm / 25.4,
                    stroke_mm
                )
            } else {
                format!(
                    "工艺提醒：{} 最小笔画宽度要求 ≥ {:.2}\" ({:.0}mm)",
                    spec.name,
                    stroke_mm / 25.4,
                    stroke_mm
                )
            }
        } else if lang.is_en() {
            format!(
                "Fabrication Note: {} requires min stroke width ≥ {:.0} mm",
                spec.name, stroke_mm
            )
        } else {
            format!("工艺提醒：{} 最小笔画宽度要求 ≥ {:.0}mm", spec.name, stroke_mm)
        };
        global_warnings.push(warn);
    }

    QuoteSummary {
        lines,
        extra_note,
        extra_usd,
        total_usd,
        global_warnings,
        active_count: active_qty,
    }
}

/// Generate clean customer-ready plain text quote (USD)
pub fn format_quote_text(
    spec: &ProductEntry,
    derivative_idx: usize,
    thickness: &str,
    summary: &QuoteSummary,
    lang: Lang,
) -> String {
    let deriv_name = spec
        .derivatives
        .get(derivative_idx)
        .map(|d| d.name.as_str())
        .unwrap_or("Standard");
    let mut out = String::new();
    out.push_str(tr(lang, "=== SIGNAGE QUOTATION ===\n", "【广告字估价单 (USD)】\n"));
    out.push_str(&format!(
        "{}: {} ({})\n",
        tr(lang, "Product", "款式"),
        spec.name,
        deriv_name
    ));
    out.push_str(&format!(
        "{}: {} | {}: {}\n",
        tr(lang, "Environment", "推荐环境"),
        spec.environment,
        tr(lang, "Depth", "厚度"),
        thickness
    ));
    if !spec.material.is_empty() {
        out.push_str(&format!(
            "{}: {}\n",
            tr(lang, "Material", "材质"),
            spec.material
        ));
    }
    if !spec.install_methods.is_empty() {
        out.push_str(&format!(
            "{}: {}\n",
            tr(lang, "Mounting", "安装方式"),
            spec.install_methods
        ));
    }
    out.push_str("----------------------------\n");
    for line in &summary.lines {
        out.push_str(&format!(
            "{} | {} | {} => ${:.2}\n",
            line.label, line.metric_text, line.unit_price_text, line.subtotal_usd
        ));
    }
    if let Some(ref extra) = summary.extra_note {
        out.push_str(&format!("{} => ${:.2}\n", extra, summary.extra_usd));
    }
    out.push_str("----------------------------\n");
    out.push_str(&format!(
        "{}: {}\n",
        tr(lang, "Total Items", "总计数量"),
        summary.active_count
    ));
    out.push_str(&format!(
        "{}: ${:.2} USD\n",
        tr(lang, "Estimated Total", "预估总价"),
        summary.total_usd
    ));
    if !spec.notes.is_empty() {
        out.push_str(&format!("{}: {}\n", tr(lang, "Notes", "备注"), spec.notes));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_global_catalog_tiers_and_control_box() {
        let cat = PriceCatalog::default_builtin();
        // Front-Lit Channel Letters ($/in)
        assert_eq!(lookup_tier_price(&cat.products[0].tiers, 12.0), 2.50);
        assert_eq!(lookup_tier_price(&cat.products[0].tiers, 24.0), 3.00);
        // 4ft Foldable Frame RGB: 7 pcs @ $114 + 2 control boxes @ $100 = $998
        let frame = cat
            .products
            .iter()
            .find(|p| p.name.contains("Foldable Frame"))
            .unwrap();
        let items = vec![QuoteItemInput {
            label: "LOVE".to_string(),
            enabled: true,
            width_cm: 100.0,
            height_cm: 122.0,
            path_length_m: 0.0,
            quantity: 7,
            product_override: None,
        }];
        let params = QuoteParams {
            catalog: &cat,
            product: frame,
            derivative_idx: 1,
            size_basis: SizeCalcBasis::Height,
            include_control_box: true,
            custom_unit: CustomUnit::PerInch,
            custom_unit_price_usd: 0.0,
            price_multiplier: 1.0,
            power_supply_usd: 0.0,
            min_billable_cm: 0.0,
            use_imperial: true,
            lang: Lang::En,
        };
        let summary = calculate_quote(&items, &params);
        assert!((summary.total_usd - 998.0).abs() < 1e-6);
    }

    #[test]
    fn test_export_and_reimport_csv_catalog() {
        let cat = PriceCatalog::default_builtin();
        let tmp = std::env::temp_dir().join("sign_quoter_global_catalog_test.csv");
        cat.export_csv(&tmp).unwrap();
        let loaded = PriceCatalog::import_standard_file(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded.products.len(), cat.products.len());
    }
}
