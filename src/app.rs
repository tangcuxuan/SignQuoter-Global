use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

use eframe::egui;
use egui::{Color32, ColorImage, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, Vec2};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ai::{
    build_annotated_preview_base64, call_ai_parse_price_table, call_quote_assistant_multiturn,
    fetch_models, test_connection, AiAction, AiCallOutcome, ApiProfile, QUOTE_SYSTEM_PROMPT,
};
use crate::analyzer::{
    analyze_image_rgba, load_file, load_pdf_page, AnalyzedDocument, DetectedBox, DocKind,
    ImageDetectConfig, Rect2D,
};
use crate::i18n::{tr, Lang};
use crate::pricing::{
    calculate_quote, format_quote_text, read_spreadsheet_as_text, CustomUnit, PriceCatalog,
    PricingMode, ProductEntry, QuoteItemInput, QuoteParams, SizeCalcBasis, CM_PER_INCH,
    FT_PER_METER,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum DimUnit {
    In,
    Ft,
    Mm,
    Cm,
    M,
}

impl Default for DimUnit {
    fn default() -> Self {
        DimUnit::In
    }
}

impl DimUnit {
    fn label(&self) -> &'static str {
        match self {
            DimUnit::In => "in",
            DimUnit::Ft => "ft",
            DimUnit::Mm => "mm",
            DimUnit::Cm => "cm",
            DimUnit::M => "m",
        }
    }

    fn is_imperial(&self) -> bool {
        matches!(self, DimUnit::In | DimUnit::Ft)
    }

    /// 1 unit = how many cm
    fn to_cm_factor(&self) -> f64 {
        match self {
            DimUnit::In => CM_PER_INCH,
            DimUnit::Ft => 30.48,
            DimUnit::Mm => 0.1,
            DimUnit::Cm => 1.0,
            DimUnit::M => 100.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedSettings {
    #[serde(default)]
    lang: Lang,
    #[serde(default)]
    dim_unit: DimUnit,
    price_multiplier: f64,
    power_supply_usd: f64,
    #[serde(default = "ApiProfile::presets")]
    api_profiles: Vec<ApiProfile>,
    #[serde(default)]
    active_profile_idx: usize,
}

impl Default for SavedSettings {
    fn default() -> Self {
        Self {
            lang: Lang::En,
            dim_unit: DimUnit::In,
            price_multiplier: 1.0,
            power_supply_usd: 0.0,
            api_profiles: ApiProfile::presets(),
            active_profile_idx: 0,
        }
    }
}

fn config_file_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("sign_quoter_global_config.json")))
        .unwrap_or_else(|| PathBuf::from("sign_quoter_global_config.json"))
}

fn load_saved_settings() -> SavedSettings {
    let mut s = std::fs::read_to_string(config_file_path())
        .ok()
        .and_then(|txt| serde_json::from_str::<SavedSettings>(&txt).ok())
        .unwrap_or_default();
    if s.api_profiles.is_empty() {
        s.api_profiles = ApiProfile::presets();
    }
    if s.active_profile_idx >= s.api_profiles.len() {
        s.active_profile_idx = 0;
    }
    s
}

fn save_settings(settings: &SavedSettings) {
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = std::fs::write(config_file_path(), json);
    }
}

#[derive(Debug, Clone)]
struct StagedProject {
    name: String,
    product_name: String,
    size_desc: String,
    active_count: usize,
    total_usd: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CanvasTool {
    Browse,
    Ruler,
    SetRoi,
    AddBox,
    MergeBox,
    ChangeStyle,
    DeleteBox,
    PickColor,
}

#[derive(Clone)]
struct UndoSnapshot {
    boxes: Vec<DetectedBox>,
    cm_per_unit: f64,
    product_idx: usize,
    derivative_idx: usize,
    price_multiplier: f64,
    power_supply_usd: f64,
    custom_unit_price_usd: f64,
}

enum BgTaskResult {
    AiQuote(Result<AiCallOutcome, String>),
    AiTest(Result<String, String>),
    AiModels(Result<Vec<String>, String>),
    AiParseCatalog(Result<PriceCatalog, String>),
}

pub struct SignQuoterApp {
    lang: Lang,
    doc: AnalyzedDocument,
    texture: Option<TextureHandle>,
    img_cfg: ImageDetectConfig,
    vector_merge_gap: f64,

    // Canvas state
    zoom: f32,
    pan: Vec2,
    need_fit_view: bool,
    tool: CanvasTool,
    ruler_p1: Option<[f64; 2]>,
    ruler_p2: Option<[f64; 2]>,
    ruler_real_val: f64,
    dim_unit: DimUnit,
    drag_box_start: Option<[f64; 2]>,
    selected_box_idx: Option<usize>,
    batch_style_target: Option<usize>,

    // Pricing & quote state (USD primary)
    catalog: PriceCatalog,
    product_idx: usize,
    derivative_idx: usize,
    thickness_idx: usize,
    size_basis: SizeCalcBasis,
    price_multiplier: f64,
    power_supply_usd: f64,
    min_billable_cm: f64,
    include_control_box: bool,
    custom_unit: CustomUnit,
    custom_unit_price_usd: f64,

    // AI & API state
    api_profiles: Vec<ApiProfile>,
    active_profile_idx: usize,
    show_api_settings: bool,
    show_api_key_plain: bool,
    api_test_msg: String,
    fetched_models: Vec<String>,
    model_filter: String,
    ai_input: String,
    ai_last_reply: String,
    ai_history: Vec<Value>,
    ai_busy: bool,
    bg_rx: Option<Receiver<BgTaskResult>>,
    undo_snapshot: Option<UndoSnapshot>,
    pending_ai_catalog: Option<PriceCatalog>,

    // Multi-sign cart
    staged_projects: Vec<StagedProject>,
    show_cart_window: bool,

    // UI state
    show_price_table: bool,
    show_contact_window: bool,
    contact_copied_hint: bool,
    status_msg: String,
    total_w_edit: String,
    total_h_edit: String,
}

impl SignQuoterApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_global_fonts(&cc.egui_ctx);
        let mut style = (*cc.egui_ctx.style()).clone();
        style.spacing.item_spacing = Vec2::new(6.0, 5.0);
        cc.egui_ctx.set_style(style);

        let saved = load_saved_settings();
        let catalog = PriceCatalog::load_or_default();
        let lang = saved.lang;

        Self {
            lang,
            doc: AnalyzedDocument::empty(),
            texture: None,
            img_cfg: ImageDetectConfig::default(),
            vector_merge_gap: 2.0,
            zoom: 1.0,
            pan: Vec2::ZERO,
            need_fit_view: true,
            tool: CanvasTool::Browse,
            ruler_p1: None,
            ruler_p2: None,
            ruler_real_val: if saved.dim_unit.is_imperial() { 24.0 } else { 50.0 },
            dim_unit: saved.dim_unit,
            drag_box_start: None,
            selected_box_idx: None,
            batch_style_target: Some(2), // Non-Lit Fabricated Metal Letters
            catalog,
            product_idx: 0,
            derivative_idx: 0,
            thickness_idx: 0,
            size_basis: SizeCalcBasis::MaxSide,
            price_multiplier: saved.price_multiplier,
            power_supply_usd: saved.power_supply_usd,
            min_billable_cm: 0.0,
            include_control_box: true,
            custom_unit: CustomUnit::PerInch,
            custom_unit_price_usd: 2.50,
            api_profiles: saved.api_profiles,
            active_profile_idx: saved.active_profile_idx,
            show_api_settings: false,
            show_api_key_plain: false,
            api_test_msg: String::new(),
            fetched_models: Vec::new(),
            model_filter: String::new(),
            ai_input: String::new(),
            ai_last_reply: String::new(),
            ai_history: Vec::new(),
            ai_busy: false,
            bg_rx: None,
            undo_snapshot: None,
            pending_ai_catalog: None,
            staged_projects: Vec::new(),
            show_cart_window: false,
            show_price_table: false,
            show_contact_window: false,
            contact_copied_hint: false,
            status_msg: tr(
                lang,
                "Ready: Drop a PDF / AI / DXF / SVG / image here, or press Ctrl+V to paste a screenshot",
                "就绪：拖入 PDF / AI / DXF / SVG / 图片，或按 Ctrl+V 粘贴截图即可自动估价",
            )
            .to_string(),
            total_w_edit: String::new(),
            total_h_edit: String::new(),
        }
    }

    fn persist_settings(&self) {
        save_settings(&SavedSettings {
            lang: self.lang,
            dim_unit: self.dim_unit,
            price_multiplier: self.price_multiplier,
            power_supply_usd: self.power_supply_usd,
            api_profiles: self.api_profiles.clone(),
            active_profile_idx: self.active_profile_idx,
        });
    }

    fn active_profile(&self) -> ApiProfile {
        self.api_profiles
            .get(self.active_profile_idx)
            .cloned()
            .unwrap_or_else(|| ApiProfile::presets().remove(0))
    }

    fn current_product(&self) -> ProductEntry {
        self.catalog
            .products
            .get(self.product_idx)
            .or_else(|| self.catalog.products.first())
            .cloned()
            .unwrap_or_else(|| PriceCatalog::default_builtin().products.remove(0))
    }

    fn take_undo_snapshot(&mut self) {
        self.undo_snapshot = Some(UndoSnapshot {
            boxes: self.doc.boxes.clone(),
            cm_per_unit: self.doc.cm_per_unit,
            product_idx: self.product_idx,
            derivative_idx: self.derivative_idx,
            price_multiplier: self.price_multiplier,
            power_supply_usd: self.power_supply_usd,
            custom_unit_price_usd: self.custom_unit_price_usd,
        });
    }

    fn restore_undo_snapshot(&mut self) {
        if let Some(snap) = self.undo_snapshot.take() {
            self.doc.boxes = snap.boxes;
            self.doc.cm_per_unit = snap.cm_per_unit;
            self.product_idx = snap
                .product_idx
                .min(self.catalog.products.len().saturating_sub(1));
            self.derivative_idx = snap.derivative_idx;
            self.price_multiplier = snap.price_multiplier;
            self.power_supply_usd = snap.power_supply_usd;
            self.custom_unit_price_usd = snap.custom_unit_price_usd;
            self.sync_dimension_inputs();
            self.status_msg = tr(self.lang, "Reverted last change", "已撤销上次修改").to_string();
        }
    }

    fn clear_document(&mut self) {
        self.doc = AnalyzedDocument::empty();
        self.texture = None;
        self.img_cfg.target_color = None;
        self.ruler_p1 = None;
        self.ruler_p2 = None;
        self.drag_box_start = None;
        self.selected_box_idx = None;
        self.need_fit_view = true;
        self.total_w_edit.clear();
        self.total_h_edit.clear();
        self.ai_last_reply.clear();
        self.ai_history.clear();
        self.status_msg = tr(
            self.lang,
            "Cleared drawing and items. Drop or import the next file.",
            "已清除当前图纸与明细，可拖入或导入下一个图纸/图片",
        )
        .to_string();
    }

    fn switch_pdf_page(&mut self, ctx: &egui::Context, new_page: u32) {
        if let Some(path) = self.doc.source_path.clone() {
            match load_pdf_page(&path, new_page, &self.img_cfg) {
                Ok(doc) => self.set_document(ctx, doc),
                Err(e) => {
                    self.status_msg = format!(
                        "⚠ {}: {}",
                        tr(self.lang, "Failed to switch PDF page", "切换 PDF 页面失败"),
                        e
                    )
                }
            }
        }
    }

    fn sync_dimension_inputs(&mut self) {
        let f = self.dim_unit.to_cm_factor();
        let w = self.doc.total_content_width_cm() / f;
        let h = self.doc.total_content_height_cm() / f;
        if matches!(self.dim_unit, DimUnit::M | DimUnit::Ft) {
            self.total_w_edit = format!("{:.2}", w);
            self.total_h_edit = format!("{:.2}", h);
        } else {
            self.total_w_edit = format!("{:.1}", w);
            self.total_h_edit = format!("{:.1}", h);
        }
    }

    fn open_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.img_cfg.target_color = None;
        let cfg = self.img_cfg.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            load_file(&path, &cfg)
        }));
        match res {
            Ok(Ok(doc)) => {
                self.set_document(ctx, doc);
            }
            Ok(Err(err)) => {
                self.status_msg = format!(
                    "⚠ {}: {}",
                    tr(self.lang, "Import failed", "导入失败"),
                    err
                );
            }
            Err(payload) => {
                let detail = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                    .unwrap_or("Unknown internal error");
                self.status_msg = format!(
                    "⚠ {}: {}",
                    tr(
                        self.lang,
                        "Import error (safely caught)",
                        "导入异常（已拦截防止闪退）"
                    ),
                    detail
                );
            }
        }
    }

    fn set_document(&mut self, ctx: &egui::Context, doc: AnalyzedDocument) {
        self.texture = None;
        if let Some((w, h, ref rgba)) = doc.image_rgba {
            let (tw, th, tex_bytes) = downsample_for_texture(w, h, rgba, 2048);
            let color_image = ColorImage::from_rgba_unmultiplied([tw, th], &tex_bytes);
            self.texture = Some(ctx.load_texture(
                "imported_image",
                color_image,
                egui::TextureOptions::LINEAR,
            ));
        }
        let count = doc.boxes.iter().filter(|b| b.enabled).count();
        let total = doc.boxes.len();
        let kind_str = match doc.kind {
            DocKind::Dxf => tr(self.lang, "DXF Vector", "DXF 矢量图纸"),
            DocKind::Svg => tr(self.lang, "SVG Vector", "SVG 矢量图纸"),
            DocKind::Pdf => {
                if doc.pdf_used_vectors {
                    tr(
                        self.lang,
                        "PDF Direct Vector (Color Layers + Exact Vector Size)",
                        "PDF 矢量直读（按颜色分层连通 + 精确矢量尺寸）",
                    )
                } else {
                    tr(self.lang, "PDF Raster Mode", "PDF 扫描图模式")
                }
            }
            DocKind::Image => tr(
                self.lang,
                "Image (initialized to 39.4\" / 100cm wide — verify width or use Ruler)",
                "图片（已按默认总宽100cm初始化，请核对总宽/标尺）",
            ),
            DocKind::Empty => "",
        };
        if doc.kind == DocKind::Dxf || doc.kind == DocKind::Svg {
            self.vector_merge_gap = (doc.content_bounds.height() * 0.005).max(0.5);
        }
        let scale_extra = doc
            .auto_scale_note
            .as_ref()
            .map(|n| format!(" | {}", n))
            .unwrap_or_default();
        self.status_msg = if self.lang.is_en() {
            format!(
                "Imported \"{}\" ({}) — {} / {} items enabled{}",
                doc.name, kind_str, count, total, scale_extra
            )
        } else {
            format!(
                "已导入「{}」({}) — 已启用 {} / 共 {} 个字块{}",
                doc.name, kind_str, count, total, scale_extra
            )
        };
        self.doc = doc;
        self.ai_history.clear();
        self.ai_last_reply.clear();
        self.ruler_p1 = None;
        self.ruler_p2 = None;
        self.selected_box_idx = None;
        self.need_fit_view = true;
        self.sync_dimension_inputs();
    }

    fn paste_clipboard_image(&mut self, ctx: &egui::Context) {
        match arboard::Clipboard::new() {
            Ok(mut cb) => match cb.get_image() {
                Ok(img) => {
                    let doc = analyze_image_rgba(
                        tr(self.lang, "Clipboard Screenshot", "剪贴板截图").to_string(),
                        img.width,
                        img.height,
                        img.bytes.into_owned(),
                        &self.img_cfg,
                    );
                    self.set_document(ctx, doc);
                }
                Err(e) => {
                    self.status_msg = format!(
                        "⚠ {}: {}",
                        tr(self.lang, "No image found in clipboard", "剪贴板中未找到图片"),
                        e
                    );
                }
            },
            Err(e) => {
                self.status_msg = format!(
                    "⚠ {}: {}",
                    tr(self.lang, "Cannot access clipboard", "无法访问剪贴板"),
                    e
                );
            }
        }
    }

    fn add_manual_item(&mut self) {
        let idx = self.doc.boxes.len() + 1;
        let default_cm = if self.dim_unit.is_imperial() {
            12.0 * CM_PER_INCH // 12 inches
        } else {
            30.0 // 30 cm
        };
        self.doc.boxes.push(DetectedBox {
            label: format!(
                "{} #{}",
                tr(self.lang, "Manual", "手动项"),
                idx
            ),
            enabled: true,
            rect: Rect2D {
                min_x: 0.0,
                min_y: 0.0,
                max_x: default_cm / self.doc.cm_per_unit.max(1e-6),
                max_y: default_cm / self.doc.cm_per_unit.max(1e-6),
            },
            raw_path_len: 100.0 / self.doc.cm_per_unit.max(1e-6),
            quantity: 1,
            color: [100, 200, 255],
            color_layer: usize::MAX,
            product_override: None,
            manual_override: Some((default_cm, default_cm, 1.0)),
        });
    }

    fn build_ai_context_summary(&self) -> String {
        let prod = self.current_product();
        let avail_names: Vec<&str> = self.catalog.products.iter().map(|p| p.name.as_str()).collect();
        let cm_u = self.doc.cm_per_unit;
        let tw_cm = self.doc.total_content_width_cm();
        let th_cm = self.doc.total_content_height_cm();
        let mut s = format!(
            "Current Product: {} | Available Products: {}\nMultiplier: {:.2} | Power Supply/Add-on: ${:.0} USD\nOverall Content Size: {:.1} × {:.1} in ({:.1} × {:.1} cm)\nItems (1-based index):\n",
            prod.name,
            avail_names.join(", "),
            self.price_multiplier,
            self.power_supply_usd,
            tw_cm / CM_PER_INCH,
            th_cm / CM_PER_INCH,
            tw_cm,
            th_cm
        );
        for (i, b) in self.doc.boxes.iter().enumerate().take(120) {
            let w_cm = b.width_cm(cm_u);
            let h_cm = b.height_cm(cm_u);
            s.push_str(&format!(
                "#{} [{}] {} W:{:.1}\"×H:{:.1}\" ({:.1}×{:.1}cm) Qty:{} RGB({},{},{})\n",
                i + 1,
                if b.enabled { "ON" } else { "OFF" },
                b.label,
                w_cm / CM_PER_INCH,
                h_cm / CM_PER_INCH,
                w_cm,
                h_cm,
                b.quantity,
                b.color[0],
                b.color[1],
                b.color[2]
            ));
        }
        s
    }

    fn trigger_ai_quote_prompt(&mut self, prompt: String) {
        if self.ai_busy {
            return;
        }
        let profile = self.active_profile();
        if profile.api_key.trim().is_empty()
            && !profile.base_url.contains("127.0.0.1")
            && !profile.base_url.contains("localhost")
        {
            self.show_api_settings = true;
            self.status_msg = tr(
                self.lang,
                "⚠ Please enter your API Key in \"🤖 AI / API Settings\" first",
                "⚠ 请先在「🤖 AI/API 设置」中填入 API Key",
            )
            .to_string();
            return;
        }

        if self.ai_history.is_empty() {
            self.ai_history
                .push(json!({"role": "system", "content": QUOTE_SYSTEM_PROMPT}));
            let ctx_summary = self.build_ai_context_summary();
            let first_text = format!(
                "[Initial Drawing Quote State]\n{}\n\n[User Instruction]\n{}",
                ctx_summary, prompt
            );
            let b64 = if profile.supports_vision {
                build_annotated_preview_base64(&self.doc)
            } else {
                None
            };
            let user_content = if let Some(b64) = b64 {
                json!([
                    {"type": "text", "text": first_text},
                    {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{}", b64)}}
                ])
            } else {
                json!(first_text)
            };
            self.ai_history
                .push(json!({"role": "user", "content": user_content}));
        } else {
            if self.ai_history.len() > 20 {
                let mut trimmed = Vec::with_capacity(14);
                trimmed.extend(self.ai_history[0..3].iter().cloned());
                let tail_start = self.ai_history.len().saturating_sub(10);
                trimmed.extend(self.ai_history[tail_start..].iter().cloned());
                self.ai_history = trimmed;
            }
            let prod = self.current_product();
            let active_cnt = self.doc.boxes.iter().filter(|b| b.enabled).count();
            let delta = format!(
                "(Current state: Product={}, Multiplier={:.2}, PowerSupply=${:.0}, Enabled={} items)\n[New User Instruction]\n{}",
                prod.name, self.price_multiplier, self.power_supply_usd, active_cnt, prompt
            );
            self.ai_history
                .push(json!({"role": "user", "content": delta}));
        }

        let messages = self.ai_history.clone();
        let (tx, rx) = mpsc::channel();
        self.bg_rx = Some(rx);
        self.ai_busy = true;
        self.status_msg = if self.lang.is_en() {
            format!("🤖 Asking {} to analyze & update quote...", profile.name)
        } else {
            format!("🤖 正在请求 {} 分析并调整估价...", profile.name)
        };

        std::thread::spawn(move || {
            let res = call_quote_assistant_multiturn(&profile, messages);
            let _ = tx.send(BgTaskResult::AiQuote(res));
        });
    }

    fn apply_ai_actions(&mut self, actions: &[AiAction]) {
        if actions.is_empty() {
            return;
        }
        self.take_undo_snapshot();
        let mut settings_dirty = false;

        for act in actions {
            match act {
                AiAction::SetProduct { name, derivative } => {
                    let qlow = name.to_lowercase();
                    if let Some((idx, p)) = self.catalog.products.iter().enumerate().find(|(_, p)| {
                        let plow = p.name.to_lowercase();
                        plow.contains(&qlow) || qlow.contains(&plow)
                    }) {
                        self.product_idx = idx;
                        self.derivative_idx = 0;
                        self.thickness_idx = 0;
                        if let Some(dname) = derivative {
                            let dlow = dname.to_lowercase();
                            if let Some((di, _)) = p.derivatives.iter().enumerate().find(|(_, d)| {
                                let tlow = d.name.to_lowercase();
                                tlow.contains(&dlow) || dlow.contains(&tlow)
                            }) {
                                self.derivative_idx = di;
                            }
                        }
                    }
                }
                AiAction::SetParams {
                    price_multiplier,
                    power_supply_usd,
                    custom_unit_price_usd,
                } => {
                    if let Some(m) = price_multiplier {
                        self.price_multiplier = m.clamp(0.1, 5.0);
                        settings_dirty = true;
                    }
                    if let Some(p) = power_supply_usd {
                        self.power_supply_usd = p.clamp(0.0, 2000.0);
                        settings_dirty = true;
                    }
                    if let Some(cu) = custom_unit_price_usd {
                        self.custom_unit_price_usd = cu.max(0.0);
                    }
                }
                AiAction::SetScaleFactor { factor } => {
                    if *factor > 0.01 && *factor < 100.0 {
                        self.doc.cm_per_unit *= *factor;
                        self.sync_dimension_inputs();
                    }
                }
                AiAction::SetTotalWidthCm { width_cm } => {
                    self.doc.set_total_width_cm(*width_cm);
                    self.sync_dimension_inputs();
                }
                AiAction::SetTotalHeightCm { height_cm } => {
                    self.doc.set_total_height_cm(*height_cm);
                    self.sync_dimension_inputs();
                }
                AiAction::SetTotalWidthIn { width_in } => {
                    self.doc.set_total_width_cm(*width_in * CM_PER_INCH);
                    self.sync_dimension_inputs();
                }
                AiAction::SetTotalHeightIn { height_in } => {
                    self.doc.set_total_height_cm(*height_in * CM_PER_INCH);
                    self.sync_dimension_inputs();
                }
                AiAction::SetItemsEnabled { indices, enabled } => {
                    for &idx1 in indices {
                        if idx1 >= 1 && idx1 <= self.doc.boxes.len() {
                            self.doc.boxes[idx1 - 1].enabled = *enabled;
                        }
                    }
                }
                AiAction::SetItemsProduct {
                    indices,
                    product_name,
                } => {
                    let target_idx = product_name.as_deref().and_then(|name| {
                        if name.trim().is_empty() {
                            return None;
                        }
                        let qlow = name.to_lowercase();
                        self.catalog.products.iter().position(|p| {
                            let plow = p.name.to_lowercase();
                            plow.contains(&qlow) || qlow.contains(&plow)
                        })
                    });
                    for &idx1 in indices {
                        if idx1 >= 1 && idx1 <= self.doc.boxes.len() {
                            self.doc.boxes[idx1 - 1].product_override = target_idx;
                        }
                    }
                }
                AiAction::FilterBySize {
                    min_cm,
                    max_cm,
                    enabled,
                } => {
                    let cm_u = self.doc.cm_per_unit;
                    for b in &mut self.doc.boxes {
                        let sz = b.width_cm(cm_u).max(b.height_cm(cm_u));
                        let ge_min = min_cm.map(|m| sz >= m).unwrap_or(true);
                        let le_max = max_cm.map(|m| sz <= m).unwrap_or(true);
                        if ge_min && le_max {
                            b.enabled = *enabled;
                        }
                    }
                }
                AiAction::MergeItems { indices } => {
                    let mut valid: Vec<usize> = indices
                        .iter()
                        .filter_map(|&i1| {
                            if i1 >= 1 && i1 <= self.doc.boxes.len() {
                                Some(i1 - 1)
                            } else {
                                None
                            }
                        })
                        .collect();
                    valid.sort_unstable();
                    valid.dedup();
                    if valid.len() >= 2 {
                        let mut merged_rect = Rect2D::empty();
                        let mut merged_path = 0.0;
                        let first = &self.doc.boxes[valid[0]];
                        let first_label = first.label.clone();
                        let first_color = first.color;
                        let first_layer = first.color_layer;
                        for &i in &valid {
                            merged_rect = merged_rect.union(&self.doc.boxes[i].rect);
                            merged_path += self.doc.boxes[i].raw_path_len;
                        }
                        for &i in valid.iter().rev() {
                            self.doc.boxes.remove(i);
                        }
                        self.doc.boxes.insert(
                            valid[0],
                            DetectedBox {
                                label: first_label,
                                enabled: true,
                                rect: merged_rect,
                                raw_path_len: merged_path,
                                quantity: 1,
                                color: first_color,
                                color_layer: first_layer,
                                product_override: None,
                                manual_override: None,
                            },
                        );
                    }
                }
                AiAction::SetAllQuantity { quantity } => {
                    let q = (*quantity).clamp(1, 999);
                    for b in &mut self.doc.boxes {
                        if b.enabled {
                            b.quantity = q;
                        }
                    }
                }
                AiAction::AddItem {
                    label,
                    width_cm,
                    height_cm,
                    quantity,
                } => {
                    self.doc.boxes.push(DetectedBox {
                        label: label.clone(),
                        enabled: true,
                        rect: Rect2D::default(),
                        raw_path_len: 0.0,
                        quantity: (*quantity).max(1),
                        color: [255, 200, 90],
                        color_layer: usize::MAX,
                        product_override: None,
                        manual_override: Some((
                            *width_cm,
                            *height_cm,
                            (*width_cm + *height_cm) / 100.0,
                        )),
                    });
                }
            }
        }

        if settings_dirty {
            self.persist_settings();
        }
    }

    fn trigger_import_price_table(&mut self, force_ai: bool) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter(
                tr(self.lang, "Price Catalog (Excel / CSV)", "价格表 (Excel / CSV)"),
                &["xlsx", "xls", "csv"],
            )
            .pick_file()
        else {
            return;
        };

        if !force_ai {
            match PriceCatalog::import_standard_file(&path) {
                Ok(cat) => {
                    let count = cat.products.len();
                    self.catalog = cat;
                    self.product_idx = 0;
                    self.derivative_idx = 0;
                    let _ = self.catalog.save_to_disk();
                    self.status_msg = if self.lang.is_en() {
                        format!("✅ Imported standard price catalog ({} products) and saved", count)
                    } else {
                        format!("✅ 已离线导入标准价格表（共 {} 个款式）并永久保存", count)
                    };
                    return;
                }
                Err(e) if e == "NOT_STANDARD_TEMPLATE" => {}
                Err(e) => {
                    self.status_msg = format!(
                        "⚠ {}: {}",
                        tr(self.lang, "Failed to import price catalog", "导入价格表失败"),
                        e
                    );
                    return;
                }
            }
        }

        let profile = self.active_profile();
        if profile.api_key.trim().is_empty()
            && !profile.base_url.contains("127.0.0.1")
            && !profile.base_url.contains("localhost")
        {
            self.show_api_settings = true;
            self.status_msg = tr(
                self.lang,
                "⚠ Non-standard spreadsheet detected — enter an API Key in \"🤖 AI / API Settings\" to parse with AI",
                "⚠ 该表格为非标准排版，请先在「🤖 AI/API 设置」填入 API Key 以启用 AI 智能解析",
            )
            .to_string();
            return;
        }
        match read_spreadsheet_as_text(&path) {
            Ok(raw_text) => {
                let (tx, rx) = mpsc::channel();
                self.bg_rx = Some(rx);
                self.ai_busy = true;
                self.status_msg = tr(
                    self.lang,
                    "🤖 Parsing raw price spreadsheet with AI, please wait...",
                    "🤖 正在用 AI 解析原始价格表，请稍候...",
                )
                .to_string();
                std::thread::spawn(move || {
                    let res = call_ai_parse_price_table(&profile, &raw_text);
                    let _ = tx.send(BgTaskResult::AiParseCatalog(res));
                });
            }
            Err(e) => {
                self.status_msg = format!(
                    "⚠ {}: {}",
                    tr(self.lang, "Failed to read spreadsheet", "读取表格失败"),
                    e
                );
            }
        }
    }

    fn poll_bg_tasks(&mut self, ctx: &egui::Context) {
        if let Some(ref rx) = self.bg_rx {
            if let Ok(msg) = rx.try_recv() {
                self.ai_busy = false;
                self.bg_rx = None;
                match msg {
                    BgTaskResult::AiQuote(Ok(outcome)) => {
                        let act_count = outcome.response.actions.len();
                        self.ai_history.push(json!({
                            "role": "assistant",
                            "content": outcome.raw_assistant_content
                        }));
                        self.apply_ai_actions(&outcome.response.actions);
                        self.ai_last_reply = outcome.response.reply;
                        let cache_str = match (outcome.cache_hit_tokens, outcome.prompt_tokens) {
                            (Some(hit), Some(tot)) if tot > 0 => {
                                format!(
                                    " | Cache {:.0}% ({}/{})",
                                    (hit as f64 / tot as f64) * 100.0,
                                    hit,
                                    tot
                                )
                            }
                            _ => String::new(),
                        };
                        self.status_msg = if self.lang.is_en() {
                            format!(
                                "✅ AI applied {} action(s) and recalculated quote{}",
                                act_count, cache_str
                            )
                        } else {
                            format!("✅ AI 已执行 {} 项调整并重新算价{}", act_count, cache_str)
                        };
                    }
                    BgTaskResult::AiQuote(Err(e)) => {
                        if self
                            .ai_history
                            .last()
                            .and_then(|m| m.get("role"))
                            .and_then(|r| r.as_str())
                            == Some("user")
                        {
                            self.ai_history.pop();
                        }
                        self.status_msg = format!(
                            "⚠ {}: {}",
                            tr(self.lang, "AI request failed", "AI 调价失败"),
                            e
                        );
                    }
                    BgTaskResult::AiTest(Ok(ok)) => {
                        self.api_test_msg = format!("✅ {}", ok);
                    }
                    BgTaskResult::AiTest(Err(e)) => {
                        self.api_test_msg = format!("⚠ {}", e);
                    }
                    BgTaskResult::AiModels(Ok(models)) => {
                        self.api_test_msg = if self.lang.is_en() {
                            format!("✅ Found {} models — click one below to select", models.len())
                        } else {
                            format!("✅ 已获取 {} 个可用模型，请在下方直接点选", models.len())
                        };
                        self.fetched_models = models;
                        self.model_filter.clear();
                    }
                    BgTaskResult::AiModels(Err(e)) => {
                        self.api_test_msg = format!("⚠ {}", e);
                    }
                    BgTaskResult::AiParseCatalog(Ok(cat)) => {
                        self.status_msg = if self.lang.is_en() {
                            format!(
                                "🤖 AI parsed {} products — review and confirm in the dialog",
                                cat.products.len()
                            )
                        } else {
                            format!(
                                "🤖 AI 解析完成（共 {} 个款式），请在弹窗中核对并确认应用",
                                cat.products.len()
                            )
                        };
                        self.pending_ai_catalog = Some(cat);
                    }
                    BgTaskResult::AiParseCatalog(Err(e)) => {
                        self.status_msg = format!(
                            "⚠ {}: {}",
                            tr(self.lang, "AI catalog parsing failed", "AI 解析价格表失败"),
                            e
                        );
                    }
                }
            } else {
                ctx.request_repaint();
            }
        }
    }

    fn current_quote_inputs(&self) -> Vec<QuoteItemInput> {
        let cm_per_u = self.doc.cm_per_unit;
        self.doc
            .boxes
            .iter()
            .map(|b| QuoteItemInput {
                label: b.label.clone(),
                enabled: b.enabled,
                width_cm: b.width_cm(cm_per_u),
                height_cm: b.height_cm(cm_per_u),
                path_length_m: b.path_length_m(cm_per_u),
                quantity: b.quantity,
                product_override: b.product_override,
            })
            .collect()
    }

    fn export_csv(&mut self, spec: &ProductEntry, summary: &crate::pricing::QuoteSummary) {
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("SignQuote.csv")
            .add_filter("CSV Spreadsheet", &["csv"])
            .save_file()
        {
            let mut csv = String::from(
                "\u{FEFF}Item,Metric,Unit Price,Subtotal (USD),Fabrication Notes\n",
            );
            let esc = |s: &str| s.replace('"', "\"\"");
            for line in &summary.lines {
                let warn = line.warnings.join(";");
                csv.push_str(&format!(
                    "\"{}\",\"{}\",\"{}\",{:.2},\"{}\"\n",
                    esc(&line.label),
                    esc(&line.metric_text),
                    esc(&line.unit_price_text),
                    line.subtotal_usd,
                    esc(&warn)
                ));
            }
            if let Some(ref extra) = summary.extra_note {
                csv.push_str(&format!(
                    "\"{}\",\"Add-on / PSU\",\"\",{:.2},\"\"\n",
                    esc(extra),
                    summary.extra_usd
                ));
            }
            csv.push_str(&format!(
                "\"TOTAL ({})\",\"{} items\",\"\",{:.2},\"USD\"\n",
                esc(&spec.name),
                summary.active_count,
                summary.total_usd
            ));
            match std::fs::write(&path, csv) {
                Ok(_) => {
                    self.status_msg = format!(
                        "✅ {}: {}",
                        tr(self.lang, "Exported quote CSV", "已导出报价单"),
                        path.display()
                    )
                }
                Err(e) => {
                    self.status_msg = format!(
                        "⚠ {}: {}",
                        tr(self.lang, "Export failed", "导出失败"),
                        e
                    )
                }
            }
        }
    }
}

impl eframe::App for SignQuoterApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_bg_tasks(ctx);

        // Drag-and-drop file import
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(path) = dropped.into_iter().next() {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if ext == "xlsx" || ext == "xls" || ext == "csv" {
                match PriceCatalog::import_standard_file(&path) {
                    Ok(cat) => {
                        let c = cat.products.len();
                        self.catalog = cat;
                        self.product_idx = 0;
                        self.derivative_idx = 0;
                        let _ = self.catalog.save_to_disk();
                        self.status_msg = if self.lang.is_en() {
                            format!("✅ Imported standard price catalog ({} products)", c)
                        } else {
                            format!("✅ 已导入标准价格表（{} 个款式）", c)
                        };
                    }
                    Err(_) => {
                        self.status_msg = tr(
                            self.lang,
                            "Tip: Non-standard sheet dropped — click \"🤖 AI Parse Raw Sheet\" in Price Catalog",
                            "提示：拖入的是非标准表格，请在「📖 价目表」里点「🤖 AI 解析原始表格」导入",
                        )
                        .to_string();
                        self.show_price_table = true;
                    }
                }
            } else {
                self.open_path(ctx, path);
            }
        }

        // Global shortcuts: Ctrl+V paste, Ctrl+Z undo, Delete/Backspace delete box
        if !ctx.wants_keyboard_input() {
            if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::V)) {
                self.paste_clipboard_image(ctx);
            }
            if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Z)) {
                self.restore_undo_snapshot();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
            {
                if let Some(idx) = self.selected_box_idx.take() {
                    if idx < self.doc.boxes.len() {
                        self.take_undo_snapshot();
                        let name = self.doc.boxes.remove(idx).label;
                        self.status_msg = if self.lang.is_en() {
                            format!("Deleted \"{}\" (Ctrl+Z to undo)", name)
                        } else {
                            format!("已删除「{}」（按 Ctrl+Z 可撤销）", name)
                        };
                    }
                }
            }
        }

        if self.product_idx >= self.catalog.products.len() {
            self.product_idx = 0;
        }
        let spec = self.current_product();
        if self.derivative_idx >= spec.derivatives.len() {
            self.derivative_idx = 0;
        }
        if self.thickness_idx >= spec.thicknesses.len() {
            self.thickness_idx = 0;
        }

        let lang = self.lang;

        // Top toolbar
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(tr(lang, "📂 Import Drawing", "📂 导入/更换图纸"))
                    .on_hover_text(tr(
                        lang,
                        "Supports PDF / AI / DXF / SVG / PNG / JPG / WebP. Dropping a new file replaces the current one.",
                        "支持 PDF / AI / DXF / SVG / 图片；再次导入或直接拖入新文件会自动替换",
                    ))
                    .clicked()
                {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter(
                            tr(lang, "All Supported Drawings & Images", "全部支持的图纸与图片"),
                            &["pdf", "ai", "dxf", "svg", "png", "jpg", "jpeg", "bmp", "webp"],
                        )
                        .add_filter("PDF / AI", &["pdf", "ai"])
                        .add_filter("CAD / Vector (DXF, SVG)", &["dxf", "svg"])
                        .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "webp"])
                        .pick_file()
                    {
                        self.open_path(ctx, path);
                    }
                }
                if ui
                    .button(tr(lang, "📋 Paste", "📋 粘贴截图"))
                    .on_hover_text(tr(
                        lang,
                        "Ctrl+V to paste a screenshot directly from clipboard",
                        "Ctrl+V 直接粘贴截图",
                    ))
                    .clicked()
                {
                    self.paste_clipboard_image(ctx);
                }
                let has_content = self.doc.kind != DocKind::Empty || !self.doc.boxes.is_empty();
                if ui
                    .add_enabled(
                        has_content,
                        egui::Button::new(
                            RichText::new(tr(lang, "🗑 Clear", "🗑 清除图纸")).color(if has_content {
                                Color32::from_rgb(255, 130, 130)
                            } else {
                                Color32::GRAY
                            }),
                        ),
                    )
                    .clicked()
                {
                    self.clear_document();
                }

                ui.separator();

                if ui
                    .selectable_label(
                        self.show_price_table,
                        tr(lang, "📖 Price Catalog", "📖 价目表/导表"),
                    )
                    .on_hover_text(tr(
                        lang,
                        "View/edit USD price catalog, import Excel/CSV, or export template",
                        "查看当前 USD 价格表、导入 Excel/CSV 新价格表或导出模板",
                    ))
                    .clicked()
                {
                    self.show_price_table = !self.show_price_table;
                }
                if ui
                    .selectable_label(
                        self.show_api_settings,
                        tr(lang, "🤖 AI / API", "🤖 AI/API 设置"),
                    )
                    .on_hover_text(tr(
                        lang,
                        "Configure OpenAI / Gemini / OpenRouter / DeepSeek / Ollama API",
                        "配置 OpenAI / Gemini / OpenRouter / DeepSeek / Ollama 大模型接口",
                    ))
                    .clicked()
                {
                    self.show_api_settings = !self.show_api_settings;
                }
                let cart_lbl = format!(
                    "🧾 {} ({})",
                    tr(lang, "Cart", "汇总清单"),
                    self.staged_projects.len()
                );
                if ui
                    .selectable_label(self.show_cart_window, cart_lbl)
                    .on_hover_text(tr(
                        lang,
                        "Combine multiple signs into a single customer quote",
                        "查看暂存的多套招牌汇总报价，一键复制给客户",
                    ))
                    .clicked()
                {
                    self.show_cart_window = !self.show_cart_window;
                }
                if ui
                    .selectable_label(
                        self.show_contact_window,
                        tr(lang, "✉ Contact", "✉ 联系作者"),
                    )
                    .on_hover_text(tr(
                        lang,
                        "Feedback, feature requests, or bug reports",
                        "功能建议、修改意见或问题反馈",
                    ))
                    .clicked()
                {
                    self.show_contact_window = !self.show_contact_window;
                    if self.show_contact_window {
                        self.contact_copied_hint = false;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut cfg_changed = false;

                    // One-click EN / 中文 language toggle
                    let lang_btn = if self.lang.is_en() {
                        "🌐 EN / 中文"
                    } else {
                        "🌐 中文 / EN"
                    };
                    if ui
                        .button(lang_btn)
                        .on_hover_text(tr(
                            lang,
                            "Switch interface language (English / Chinese)",
                            "一键切换界面语言（英文 / 中文）",
                        ))
                        .clicked()
                    {
                        self.lang = self.lang.toggle();
                        cfg_changed = true;
                    }

                    ui.separator();

                    cfg_changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.power_supply_usd)
                                .speed(1.0)
                                .range(0.0..=2000.0)
                                .prefix("$")
                                .fixed_decimals(0),
                        )
                        .on_hover_text(tr(
                            lang,
                            "Fixed power supply / UL transformer / add-on fee per sign (USD). Set $0 to disable.",
                            "每套字固定电源/附加费（USD），设为 $0 则不计；修改后自动保存",
                        ))
                        .changed();
                    ui.label(tr(lang, "PSU/Add-on:", "电源/附加:"));

                    cfg_changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.price_multiplier)
                                .speed(0.01)
                                .range(0.1..=5.0)
                                .fixed_decimals(2),
                        )
                        .on_hover_text(tr(
                            lang,
                            "Markup / discount multiplier (e.g. 1.00 = list price, 1.25 = +25%, 0.90 = 10% off)",
                            "加价/折扣系数（如 1.00 为原价，1.25 为加价25%，0.90 为九折）",
                        ))
                        .changed();
                    ui.label(tr(lang, "Markup:", "系数:"));

                    if cfg_changed {
                        self.persist_settings();
                    }
                });
            });
            ui.add_space(2.0);
        });

        // Bottom status bar
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let color = if self.status_msg.starts_with('⚠') {
                    Color32::from_rgb(255, 130, 100)
                } else if self.status_msg.starts_with('✅') {
                    Color32::from_rgb(100, 230, 150)
                } else {
                    Color32::GRAY
                };
                ui.label(RichText::new(&self.status_msg).small().color(color));
            });
        });

        // Right panel: product selector, items table, total USD, AI assistant
        let max_right_w = (ctx.screen_rect().width() * 0.50).max(420.0);
        egui::SidePanel::right("quote_panel")
            .resizable(true)
            .default_width(480.0)
            .min_width(390.0)
            .max_width(max_right_w)
            .show(ctx, |ui| {
                self.render_quote_panel(ui, &spec);
            });

        // Center panel: interactive drawing canvas
        egui::CentralPanel::default().show(ctx, |ui| {
            self.render_canvas_panel(ctx, ui);
        });

        if self.show_price_table {
            self.render_price_table_window(ctx);
        }
        if self.show_api_settings {
            self.render_api_settings_window(ctx);
        }
        if self.pending_ai_catalog.is_some() {
            self.render_ai_catalog_preview_window(ctx);
        }
        if self.show_cart_window {
            self.render_cart_window(ctx);
        }
        if self.show_contact_window {
            self.render_contact_window(ctx);
        }
    }
}

impl SignQuoterApp {
    fn render_canvas_panel(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let lang = self.lang;
        let mut target_pdf_page: Option<u32> = None;

        // Canvas toolbar
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(
                &mut self.tool,
                CanvasTool::Browse,
                tr(lang, "👆 Select/Pan", "👆 点选/拖拽"),
            );
            ui.selectable_value(
                &mut self.tool,
                CanvasTool::Ruler,
                tr(lang, "📏 Ruler", "📏 两点标尺"),
            );
            ui.selectable_value(
                &mut self.tool,
                CanvasTool::SetRoi,
                tr(lang, "🔲 Set ROI", "🔲 限定识别区"),
            )
            .on_hover_text(tr(
                lang,
                "Drag a box around the sign area to exclude title blocks, notes, and borders",
                "拉框圈出要报价的区域，自动屏蔽框外的表格、图签和说明文字",
            ));
            if self.doc.roi.is_some()
                && ui
                    .small_button(tr(lang, "× Clear ROI", "× 清除区域"))
                    .clicked()
            {
                self.doc.roi = None;
                self.doc.apply_layer_and_roi_filters();
                self.status_msg = tr(lang, "Cleared ROI filter", "已清除识别区限制").to_string();
            }
            ui.selectable_value(
                &mut self.tool,
                CanvasTool::AddBox,
                tr(lang, "✏️ Add Box", "✏️ 框选添加"),
            );
            ui.selectable_value(
                &mut self.tool,
                CanvasTool::MergeBox,
                tr(lang, "🔗 Merge", "🔗 框选合并"),
            )
            .on_hover_text(tr(
                lang,
                "Drag over multiple parts to merge them into one item",
                "拉框圈住多个分散图形（按中心点选中），将它们合并为 1 个整体",
            ));
            ui.selectable_value(
                &mut self.tool,
                CanvasTool::ChangeStyle,
                tr(lang, "🎨 Batch Style", "🎨 框选改款"),
            )
            .on_hover_text(tr(
                lang,
                "Drag over multiple letters to assign a different product style (e.g. non-lit metal for small subtext)",
                "拉框圈住多个字母（如整排小字），一键改为其他款式",
            ));
            ui.selectable_value(
                &mut self.tool,
                CanvasTool::DeleteBox,
                tr(lang, "🧹 Delete", "🧹 框选删除"),
            )
            .on_hover_text(tr(
                lang,
                "Drag a box to delete unwanted items inside",
                "拖拽框选区域，一键删除框内多余项",
            ));
            if self.doc.kind == DocKind::Image || self.doc.kind == DocKind::Pdf {
                ui.selectable_value(
                    &mut self.tool,
                    CanvasTool::PickColor,
                    tr(lang, "🎯 Eyedropper", "🎯 吸色"),
                );
            }

            ui.separator();
            if ui.button(tr(lang, "Fit", "适应窗口")).clicked() {
                self.need_fit_view = true;
            }
            ui.label(format!("{:.0}%", self.zoom * 100.0));

            if self.doc.kind == DocKind::Pdf && self.doc.pdf_page_count > 1 {
                ui.separator();
                let cur = self.doc.pdf_page_index;
                let total = self.doc.pdf_page_count;
                if ui.add_enabled(cur > 0, egui::Button::new("◀")).clicked() {
                    target_pdf_page = Some(cur - 1);
                }
                ui.label(
                    RichText::new(if lang.is_en() {
                        format!("Page {}/{}", cur + 1, total)
                    } else {
                        format!("{}/{}页", cur + 1, total)
                    })
                    .strong()
                    .color(Color32::LIGHT_BLUE),
                );
                if ui
                    .add_enabled(cur + 1 < total, egui::Button::new("▶"))
                    .clicked()
                {
                    target_pdf_page = Some(cur + 1);
                }
            }

            if self.tool == CanvasTool::ChangeStyle {
                ui.separator();
                ui.label(tr(lang, "Set style:", "框选改为:"));
                let follow_lbl = tr(lang, "Follow Main Product", "跟随主款式");
                let target_txt = match self.batch_style_target {
                    None => follow_lbl.to_string(),
                    Some(i) => self
                        .catalog
                        .products
                        .get(i)
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| follow_lbl.to_string()),
                };
                egui::ComboBox::from_id_salt("batch_style_combo")
                    .width(170.0)
                    .selected_text(target_txt)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.batch_style_target, None, follow_lbl);
                        for (i, p) in self.catalog.products.iter().enumerate() {
                            ui.selectable_value(&mut self.batch_style_target, Some(i), &p.name);
                        }
                    });
            }

            if self.tool == CanvasTool::Ruler {
                ui.separator();
                ui.label(tr(lang, "Real length:", "实长:"));
                ui.add(
                    egui::DragValue::new(&mut self.ruler_real_val)
                        .speed(0.5)
                        .range(0.01..=100000.0)
                        .fixed_decimals(1),
                );
                for u in [DimUnit::In, DimUnit::Ft, DimUnit::Mm, DimUnit::Cm, DimUnit::M] {
                    if ui.selectable_value(&mut self.dim_unit, u, u.label()).changed() {
                        self.sync_dimension_inputs();
                        self.persist_settings();
                    }
                }
                if let (Some(p1), Some(p2)) = (self.ruler_p1, self.ruler_p2) {
                    let dist_u = ((p2[0] - p1[0]).powi(2) + (p2[1] - p1[1]).powi(2)).sqrt();
                    if dist_u > 1e-4
                        && ui
                            .button(tr(lang, "✅ Apply Scale", "✅ 应用标尺"))
                            .clicked()
                    {
                        let real_cm = self.ruler_real_val * self.dim_unit.to_cm_factor();
                        self.doc.cm_per_unit = real_cm / dist_u;
                        self.sync_dimension_inputs();
                        let f = self.dim_unit.to_cm_factor();
                        self.status_msg = if lang.is_en() {
                            format!(
                                "Scale calibrated: overall size {:.1} × {:.1} {}",
                                self.doc.total_content_width_cm() / f,
                                self.doc.total_content_height_cm() / f,
                                self.dim_unit.label()
                            )
                        } else {
                            format!(
                                "标尺校准完成：整体尺寸更新为 {:.1} × {:.1} {}",
                                self.doc.total_content_width_cm() / f,
                                self.doc.total_content_height_cm() / f,
                                self.dim_unit.label()
                            )
                        };
                    }
                } else {
                    ui.label(
                        RichText::new(tr(
                            lang,
                            "Click 2 points on drawing",
                            "请在图上点击两点",
                        ))
                        .small()
                        .color(Color32::YELLOW),
                    );
                }
            }
        });

        if let Some(p) = target_pdf_page {
            self.switch_pdf_page(ctx, p);
        }

        // Color layer checkboxes
        if !self.doc.color_layers.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(tr(lang, "Color Layers:", "颜色图层:"))
                        .small()
                        .strong(),
                );
                let mut layer_changed = false;
                for layer in &mut self.doc.color_layers {
                    let [r, g, b] = layer.rgb;
                    let swatch = Color32::from_rgb(r, g, b);
                    let label = format!("■ ({})", layer.count);
                    if ui
                        .checkbox(&mut layer.enabled, RichText::new(label).color(swatch).strong())
                        .on_hover_text(if lang.is_en() {
                            format!("RGB({},{},{}) — toggle all items of this color", r, g, b)
                        } else {
                            format!("RGB({},{},{}) — 一键开关此颜色的所有字块", r, g, b)
                        })
                        .changed()
                    {
                        layer_changed = true;
                    }
                }
                if layer_changed {
                    self.doc.apply_layer_and_roi_filters();
                }
            });
        }

        ui.separator();

        let controls_height = if self.doc.kind == DocKind::Empty { 0.0 } else { 84.0 };
        let avail = ui.available_size();
        let canvas_h = (avail.y - controls_height - 8.0).max(160.0);

        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(avail.x, canvas_h), Sense::click_and_drag());

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::from_rgb(28, 30, 36));

        if self.doc.kind == DocKind::Empty {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                tr(
                    lang,
                    "Drag & Drop a Drawing or Image Here\n\nSupported: PDF / AI / DXF / SVG / PNG / JPG / BMP / WebP\nOr click \"Import Drawing\" above, or press Ctrl+V to paste a screenshot",
                    "拖拽图纸或图片到此处\n\n支持格式：PDF / AI / DXF / SVG / PNG / JPG / BMP / WebP\n也可点击左上角「导入/更换图纸」或直接 Ctrl+V 粘贴截图",
                ),
                egui::FontId::proportional(16.0),
                Color32::from_gray(165),
            );
            return;
        }

        let cb = self.doc.canvas_bounds;
        let fit_b = if (self.doc.kind == DocKind::Dxf || self.doc.kind == DocKind::Svg)
            && self.doc.content_bounds.is_valid()
            && self.doc.content_bounds.width() > 1e-3
        {
            self.doc.content_bounds
        } else {
            cb
        };
        let doc_w = fit_b.width().max(1.0) as f32;
        let doc_h = fit_b.height().max(1.0) as f32;
        let zx = (rect.width() - 40.0).max(40.0) / doc_w;
        let zy = (rect.height() - 40.0).max(40.0) / doc_h;
        let fit_zoom = zx.min(zy).max(0.001);

        if self.need_fit_view || response.double_clicked() {
            self.zoom = fit_zoom;
            let cx = ((fit_b.min_x + fit_b.max_x) * 0.5) as f32;
            let cy = ((fit_b.min_y + fit_b.max_y) * 0.5) as f32;
            self.pan = Vec2::new(-cx * self.zoom, -cy * self.zoom);
            self.need_fit_view = false;
        }

        let center = rect.center();
        let doc_to_screen = |x: f64, y: f64, zoom: f32, pan: Vec2| -> Pos2 {
            Pos2::new(
                center.x + (x as f32) * zoom + pan.x,
                center.y + (y as f32) * zoom + pan.y,
            )
        };
        let screen_to_doc = |p: Pos2, zoom: f32, pan: Vec2| -> [f64; 2] {
            [
                ((p.x - center.x - pan.x) / zoom) as f64,
                ((p.y - center.y - pan.y) / zoom) as f64,
            ]
        };

        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.1 {
                let factor = (scroll * 0.002).exp();
                let old_zoom = self.zoom;
                let new_zoom = (old_zoom * factor).clamp(fit_zoom * 0.25, fit_zoom * 40.0);
                if let Some(hover_pos) = response.hover_pos() {
                    let rel = hover_pos - center - self.pan;
                    self.pan += rel * (1.0 - new_zoom / old_zoom);
                }
                self.zoom = new_zoom;
            }
        }

        if response.dragged_by(egui::PointerButton::Middle)
            || response.dragged_by(egui::PointerButton::Secondary)
            || (self.tool == CanvasTool::Browse
                && response.dragged_by(egui::PointerButton::Primary))
        {
            self.pan += response.drag_delta();
        }

        match self.tool {
            CanvasTool::Browse => {
                if response.clicked() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        let dp = screen_to_doc(pos, self.zoom, self.pan);
                        let mut hit: Option<(usize, f64)> = None;
                        for (idx, b) in self.doc.boxes.iter().enumerate() {
                            if dp[0] >= b.rect.min_x
                                && dp[0] <= b.rect.max_x
                                && dp[1] >= b.rect.min_y
                                && dp[1] <= b.rect.max_y
                            {
                                let area = b.rect.width() * b.rect.height();
                                if hit.map(|(_, best)| area < best).unwrap_or(true) {
                                    hit = Some((idx, area));
                                }
                            }
                        }
                        if let Some((idx, _)) = hit {
                            self.selected_box_idx = Some(idx);
                            self.doc.boxes[idx].enabled = !self.doc.boxes[idx].enabled;
                        }
                    }
                }
            }
            CanvasTool::Ruler => {
                if response.clicked() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        let dp = screen_to_doc(pos, self.zoom, self.pan);
                        if self.ruler_p1.is_none() || self.ruler_p2.is_some() {
                            self.ruler_p1 = Some(dp);
                            self.ruler_p2 = None;
                        } else {
                            self.ruler_p2 = Some(dp);
                        }
                    }
                }
            }
            CanvasTool::SetRoi => {
                if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        self.drag_box_start = Some(screen_to_doc(pos, self.zoom, self.pan));
                    }
                }
                if response.drag_stopped_by(egui::PointerButton::Primary) {
                    if let (Some(start), Some(end_pos)) =
                        (self.drag_box_start.take(), response.interact_pointer_pos())
                    {
                        let end = screen_to_doc(end_pos, self.zoom, self.pan);
                        let r = Rect2D {
                            min_x: start[0].min(end[0]),
                            min_y: start[1].min(end[1]),
                            max_x: start[0].max(end[0]),
                            max_y: start[1].max(end[1]),
                        };
                        if r.width() > 2.0 && r.height() > 2.0 {
                            self.doc.roi = Some(r);
                            self.doc.apply_layer_and_roi_filters();
                            let active = self.doc.boxes.iter().filter(|b| b.enabled).count();
                            self.status_msg = if lang.is_en() {
                                format!("ROI set — {} items enabled inside region", active)
                            } else {
                                format!("已限定识别区，框内共启用 {} 个字块", active)
                            };
                        }
                    }
                }
            }
            CanvasTool::AddBox => {
                if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        self.drag_box_start = Some(screen_to_doc(pos, self.zoom, self.pan));
                    }
                }
                if response.drag_stopped_by(egui::PointerButton::Primary) {
                    if let (Some(start), Some(end_pos)) =
                        (self.drag_box_start.take(), response.interact_pointer_pos())
                    {
                        let end = screen_to_doc(end_pos, self.zoom, self.pan);
                        let r = Rect2D {
                            min_x: start[0].min(end[0]),
                            min_y: start[1].min(end[1]),
                            max_x: start[0].max(end[0]),
                            max_y: start[1].max(end[1]),
                        };
                        if r.width() > 1e-3 && r.height() > 1e-3 {
                            let idx = self.doc.boxes.len() + 1;
                            let est_path = (r.width() + r.height()) * 1.2;
                            self.doc.boxes.push(DetectedBox {
                                label: format!("{} #{}", tr(lang, "Box", "框选"), idx),
                                enabled: true,
                                rect: r,
                                raw_path_len: est_path,
                                quantity: 1,
                                color: [100, 220, 140],
                                color_layer: usize::MAX,
                                product_override: None,
                                manual_override: None,
                            });
                        }
                    }
                }
            }
            CanvasTool::MergeBox => {
                if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        self.drag_box_start = Some(screen_to_doc(pos, self.zoom, self.pan));
                    }
                }
                if response.drag_stopped_by(egui::PointerButton::Primary) {
                    if let (Some(start), Some(end_pos)) =
                        (self.drag_box_start.take(), response.interact_pointer_pos())
                    {
                        let end = screen_to_doc(end_pos, self.zoom, self.pan);
                        let sel = Rect2D {
                            min_x: start[0].min(end[0]),
                            min_y: start[1].min(end[1]),
                            max_x: start[0].max(end[0]),
                            max_y: start[1].max(end[1]),
                        };
                        let mut indices = Vec::new();
                        for (i, b) in self.doc.boxes.iter().enumerate() {
                            if !b.enabled {
                                continue;
                            }
                            let cx = (b.rect.min_x + b.rect.max_x) * 0.5;
                            let cy = (b.rect.min_y + b.rect.max_y) * 0.5;
                            if cx >= sel.min_x
                                && cx <= sel.max_x
                                && cy >= sel.min_y
                                && cy <= sel.max_y
                            {
                                indices.push(i);
                            }
                        }
                        if indices.len() >= 2 {
                            self.take_undo_snapshot();
                            let mut merged_rect = Rect2D::empty();
                            let mut merged_path = 0.0;
                            let first_label = self.doc.boxes[indices[0]].label.clone();
                            let first_color = self.doc.boxes[indices[0]].color;
                            let first_layer = self.doc.boxes[indices[0]].color_layer;
                            for &i in &indices {
                                merged_rect = merged_rect.union(&self.doc.boxes[i].rect);
                                merged_path += self.doc.boxes[i].raw_path_len;
                            }
                            for &i in indices.iter().rev() {
                                self.doc.boxes.remove(i);
                            }
                            self.doc.boxes.insert(
                                indices[0],
                                DetectedBox {
                                    label: first_label,
                                    enabled: true,
                                    rect: merged_rect,
                                    raw_path_len: merged_path,
                                    quantity: 1,
                                    color: first_color,
                                    color_layer: first_layer,
                                    product_override: None,
                                    manual_override: None,
                                },
                            );
                            self.status_msg = if lang.is_en() {
                                format!("Merged {} items into 1", indices.len())
                            } else {
                                format!("已将 {} 个字块合并为 1 项", indices.len())
                            };
                        }
                    }
                }
            }
            CanvasTool::ChangeStyle => {
                if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        self.drag_box_start = Some(screen_to_doc(pos, self.zoom, self.pan));
                    }
                }
                if response.drag_stopped_by(egui::PointerButton::Primary) {
                    if let (Some(start), Some(end_pos)) =
                        (self.drag_box_start.take(), response.interact_pointer_pos())
                    {
                        let end = screen_to_doc(end_pos, self.zoom, self.pan);
                        let sel = Rect2D {
                            min_x: start[0].min(end[0]),
                            min_y: start[1].min(end[1]),
                            max_x: start[0].max(end[0]),
                            max_y: start[1].max(end[1]),
                        };
                        self.take_undo_snapshot();
                        let mut changed_cnt = 0usize;
                        for b in &mut self.doc.boxes {
                            let cx = (b.rect.min_x + b.rect.max_x) * 0.5;
                            let cy = (b.rect.min_y + b.rect.max_y) * 0.5;
                            if cx >= sel.min_x
                                && cx <= sel.max_x
                                && cy >= sel.min_y
                                && cy <= sel.max_y
                            {
                                b.product_override = self.batch_style_target;
                                changed_cnt += 1;
                            }
                        }
                        let target_name = match self.batch_style_target {
                            None => tr(lang, "Main Product", "跟随主款式"),
                            Some(i) => self
                                .catalog
                                .products
                                .get(i)
                                .map(|p| p.name.as_str())
                                .unwrap_or("Main Product"),
                        };
                        self.status_msg = if lang.is_en() {
                            format!("✅ Assigned {} item(s) to \"{}\"", changed_cnt, target_name)
                        } else {
                            format!("✅ 已将框内 {} 个字块改为「{}」", changed_cnt, target_name)
                        };
                    }
                }
            }
            CanvasTool::DeleteBox => {
                if response.drag_started_by(egui::PointerButton::Primary) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        self.drag_box_start = Some(screen_to_doc(pos, self.zoom, self.pan));
                    }
                }
                if response.drag_stopped_by(egui::PointerButton::Primary) {
                    if let (Some(start), Some(end_pos)) =
                        (self.drag_box_start.take(), response.interact_pointer_pos())
                    {
                        let end = screen_to_doc(end_pos, self.zoom, self.pan);
                        let sel = Rect2D {
                            min_x: start[0].min(end[0]),
                            min_y: start[1].min(end[1]),
                            max_x: start[0].max(end[0]),
                            max_y: start[1].max(end[1]),
                        };
                        self.take_undo_snapshot();
                        let before = self.doc.boxes.len();
                        self.doc
                            .boxes
                            .retain(|b| !b.rect.intersects_expanded(&sel, 0.0));
                        let removed = before.saturating_sub(self.doc.boxes.len());
                        self.status_msg = if lang.is_en() {
                            format!("Deleted {} item(s)", removed)
                        } else {
                            format!("已框选删除 {} 个识别项", removed)
                        };
                    }
                }
            }
            CanvasTool::PickColor => {
                if response.clicked() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        let dp = screen_to_doc(pos, self.zoom, self.pan);
                        if let Some(rgb) = self.doc.sample_image_rgb(dp[0], dp[1]) {
                            self.img_cfg.target_color = Some(rgb);
                            self.doc.re_detect_image(&self.img_cfg);
                            self.sync_dimension_inputs();
                            self.status_msg = if lang.is_en() {
                                format!(
                                    "Filtered by RGB({},{},{}) — {} matching items",
                                    rgb[0],
                                    rgb[1],
                                    rgb[2],
                                    self.doc.boxes.len()
                                )
                            } else {
                                format!(
                                    "已吸色过滤 RGB({},{},{}) — 识别到 {} 个匹配字块",
                                    rgb[0],
                                    rgb[1],
                                    rgb[2],
                                    self.doc.boxes.len()
                                )
                            };
                        }
                    }
                }
            }
        }

        if let Some(ref tex) = self.texture {
            let p_min = doc_to_screen(cb.min_x, cb.min_y, self.zoom, self.pan);
            let p_max = doc_to_screen(cb.max_x, cb.max_y, self.zoom, self.pan);
            painter.image(
                tex.id(),
                Rect::from_min_max(p_min, p_max),
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }

        if !self.doc.polylines.is_empty() {
            let stroke = Stroke::new(1.3_f32, Color32::from_rgb(130, 215, 255));
            for pl in &self.doc.polylines {
                if pl.points.len() >= 2 {
                    let pts: Vec<Pos2> = pl
                        .points
                        .iter()
                        .map(|p| doc_to_screen(p[0], p[1], self.zoom, self.pan))
                        .collect();
                    painter.add(egui::Shape::line(pts, stroke));
                }
            }
        }

        let cm_u = self.doc.cm_per_unit;
        let imp = self.dim_unit.is_imperial();
        for (idx, b) in self.doc.boxes.iter().enumerate() {
            if b.manual_override.is_some() && b.rect.width() <= 0.0 {
                continue;
            }
            let p_min = doc_to_screen(b.rect.min_x, b.rect.min_y, self.zoom, self.pan);
            let p_max = doc_to_screen(b.rect.max_x, b.rect.max_y, self.zoom, self.pan);
            let brect = Rect::from_min_max(p_min, p_max);

            let is_sel = self.selected_box_idx == Some(idx);
            let color = if !b.enabled {
                Color32::from_rgba_unmultiplied(140, 140, 140, 120)
            } else if is_sel {
                Color32::from_rgb(255, 200, 50)
            } else if b.product_override.is_some() {
                Color32::from_rgb(255, 175, 55)
            } else {
                Color32::from_rgb(65, 225, 130)
            };

            painter.rect_stroke(
                brect,
                1.0,
                Stroke::new(if is_sel { 2.2_f32 } else { 1.4_f32 }, color),
                egui::StrokeKind::Outside,
            );

            let tag = if imp {
                format!(
                    "#{} {:.1}\"×{:.1}\"",
                    idx + 1,
                    b.width_cm(cm_u) / CM_PER_INCH,
                    b.height_cm(cm_u) / CM_PER_INCH
                )
            } else {
                format!(
                    "#{} {:.1}×{:.1}",
                    idx + 1,
                    b.width_cm(cm_u),
                    b.height_cm(cm_u)
                )
            };
            let y_offset = if idx % 2 == 0 { -15.0 } else { -28.0 };
            let tag_pos = Pos2::new(brect.min.x + 1.0, brect.min.y + y_offset);
            let galley = painter.layout_no_wrap(tag, egui::FontId::proportional(11.0), color);
            let bg_rect = Rect::from_min_size(
                tag_pos - Vec2::new(2.0, 1.0),
                galley.size() + Vec2::new(4.0, 2.0),
            );
            painter.rect_filled(bg_rect, 2.0, Color32::from_rgba_unmultiplied(18, 22, 28, 195));
            painter.galley(tag_pos, galley, color);
        }

        if let Some(roi) = self.doc.roi {
            let r_min = doc_to_screen(roi.min_x, roi.min_y, self.zoom, self.pan);
            let r_max = doc_to_screen(roi.max_x, roi.max_y, self.zoom, self.pan);
            painter.rect_stroke(
                Rect::from_min_max(r_min, r_max),
                2.0,
                Stroke::new(2.0_f32, Color32::from_rgb(0, 220, 255)),
                egui::StrokeKind::Outside,
            );
        }

        if let (Some(start), Some(cur_pos)) = (self.drag_box_start, response.hover_pos()) {
            let p1 = doc_to_screen(start[0], start[1], self.zoom, self.pan);
            let preview = Rect::from_two_pos(p1, cur_pos);
            let preview_color = match self.tool {
                CanvasTool::DeleteBox => Color32::from_rgb(255, 85, 85),
                CanvasTool::MergeBox => Color32::from_rgb(80, 190, 255),
                CanvasTool::ChangeStyle => Color32::from_rgb(255, 175, 55),
                CanvasTool::SetRoi => Color32::from_rgb(0, 220, 255),
                _ => Color32::YELLOW,
            };
            painter.rect_stroke(
                preview,
                0.0,
                Stroke::new(1.8_f32, preview_color),
                egui::StrokeKind::Outside,
            );
        }

        if let Some(p1) = self.ruler_p1 {
            let s1 = doc_to_screen(p1[0], p1[1], self.zoom, self.pan);
            painter.circle_filled(s1, 4.5, Color32::from_rgb(255, 90, 90));
            if let Some(p2) = self.ruler_p2 {
                let s2 = doc_to_screen(p2[0], p2[1], self.zoom, self.pan);
                painter.circle_filled(s2, 4.5, Color32::from_rgb(255, 90, 90));
                painter.line_segment(
                    [s1, s2],
                    Stroke::new(2.0_f32, Color32::from_rgb(255, 90, 90)),
                );
                let mid = Pos2::new((s1.x + s2.x) * 0.5, (s1.y + s2.y) * 0.5 - 12.0);
                painter.text(
                    mid,
                    egui::Align2::CENTER_BOTTOM,
                    format!("{:.1} {}", self.ruler_real_val, self.dim_unit.label()),
                    egui::FontId::proportional(13.0),
                    Color32::from_rgb(255, 110, 110),
                );
            }
        }

        ui.add_space(4.0);

        // Bottom scale & unit selector bar
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(tr(lang, "Unit:", "单位:")).strong());
            for u in [DimUnit::In, DimUnit::Ft, DimUnit::Mm, DimUnit::Cm, DimUnit::M] {
                if ui.selectable_value(&mut self.dim_unit, u, u.label()).changed() {
                    self.sync_dimension_inputs();
                    self.persist_settings();
                }
            }
            ui.label(format!(
                "{}({}):",
                tr(lang, "Total W", "总宽"),
                self.dim_unit.label()
            ));
            let w_resp =
                ui.add(egui::TextEdit::singleline(&mut self.total_w_edit).desired_width(54.0));
            if w_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Ok(val) = self.total_w_edit.trim().parse::<f64>() {
                    self.doc.set_total_width_cm(val * self.dim_unit.to_cm_factor());
                    self.sync_dimension_inputs();
                }
            }
            if ui.small_button(tr(lang, "Set W", "套宽")).clicked() {
                if let Ok(val) = self.total_w_edit.trim().parse::<f64>() {
                    self.doc.set_total_width_cm(val * self.dim_unit.to_cm_factor());
                    self.sync_dimension_inputs();
                }
            }

            ui.label(format!(
                "{}({}):",
                tr(lang, "Total H", "总高"),
                self.dim_unit.label()
            ));
            let h_resp =
                ui.add(egui::TextEdit::singleline(&mut self.total_h_edit).desired_width(54.0));
            if h_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Ok(val) = self.total_h_edit.trim().parse::<f64>() {
                    self.doc.set_total_height_cm(val * self.dim_unit.to_cm_factor());
                    self.sync_dimension_inputs();
                }
            }
            if ui.small_button(tr(lang, "Set H", "套高")).clicked() {
                if let Ok(val) = self.total_h_edit.trim().parse::<f64>() {
                    self.doc.set_total_height_cm(val * self.dim_unit.to_cm_factor());
                    self.sync_dimension_inputs();
                }
            }

            ui.separator();
            if ui
                .small_button("×10")
                .on_hover_text(tr(lang, "Scale up 10×", "一键放大 10 倍"))
                .clicked()
            {
                self.doc.cm_per_unit *= 10.0;
                self.sync_dimension_inputs();
            }
            if ui
                .small_button("÷10")
                .on_hover_text(tr(lang, "Scale down 10×", "一键缩小 10 倍"))
                .clicked()
            {
                self.doc.cm_per_unit *= 0.1;
                self.sync_dimension_inputs();
            }

            if self.doc.kind == DocKind::Pdf {
                ui.separator();
                for (lbl, ratio) in [
                    ("1:1", 1.0),
                    ("1:2", 2.0),
                    ("1:5", 5.0),
                    ("1:10", 10.0),
                    ("1:20", 20.0),
                ] {
                    let target_cm_u = self.doc.base_cm_per_unit * ratio;
                    let active = (self.doc.cm_per_unit - target_cm_u).abs() < 1e-4;
                    if ui.selectable_label(active, lbl).clicked() {
                        self.doc.cm_per_unit = target_cm_u;
                        self.sync_dimension_inputs();
                    }
                }
            } else if self.doc.kind == DocKind::Dxf || self.doc.kind == DocKind::Svg {
                ui.separator();
                for (lbl, factor) in [("in", 2.54), ("ft", 30.48), ("mm", 0.1), ("cm", 1.0), ("m", 100.0)] {
                    let active = (self.doc.cm_per_unit - factor).abs() < 1e-4;
                    if ui.selectable_label(active, lbl).clicked() {
                        self.doc.cm_per_unit = factor;
                        self.sync_dimension_inputs();
                    }
                }
                ui.label(tr(lang, "Merge:", "合并:"));
                if ui
                    .add(
                        egui::DragValue::new(&mut self.vector_merge_gap)
                            .speed(0.5)
                            .range(0.0..=500.0)
                            .fixed_decimals(1),
                    )
                    .changed()
                {
                    self.doc.re_cluster_vectors(self.vector_merge_gap);
                }
            }
        });

        if self.doc.kind == DocKind::Image || self.doc.kind == DocKind::Pdf {
            ui.horizontal_wrapped(|ui| {
                let mut changed = false;
                changed |= ui
                    .checkbox(
                        &mut self.img_cfg.filter_red_annotations,
                        tr(lang, "Filter Red Callouts", "过滤红标注"),
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.img_cfg.filter_thin_lines,
                        tr(lang, "Filter Thin Lines", "过滤细线"),
                    )
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.img_cfg.merge_adjacent_colors,
                        tr(lang, "Merge Touching Colors", "异色相连合并"),
                    )
                    .on_hover_text(tr(
                        lang,
                        "Off: separate by color layer; On: merge touching shapes across colors",
                        "默认按颜色分开连通；勾选后异色相连也合并为1块",
                    ))
                    .changed();
                ui.label(tr(lang, "Min cm:", "最小cm:"));
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut self.img_cfg.min_size_cm)
                            .speed(0.2)
                            .range(0.0..=50.0)
                            .fixed_decimals(1),
                    )
                    .changed();
                ui.label(tr(lang, "Gap px:", "合并px:"));
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut self.img_cfg.merge_gap_px)
                            .speed(0.5)
                            .range(0.0..=80.0)
                            .fixed_decimals(0),
                    )
                    .changed();
                if let Some([r, g, b]) = self.img_cfg.target_color {
                    ui.colored_label(
                        Color32::from_rgb(r, g, b),
                        tr(lang, "■ Color Filter", "■吸色中"),
                    );
                    if ui.small_button("×").clicked() {
                        self.img_cfg.target_color = None;
                        changed = true;
                    }
                }
                if changed || ui.small_button(tr(lang, "🔄 Re-detect", "🔄重识")).clicked() {
                    let prev_cm_per_unit = self.doc.cm_per_unit;
                    self.doc.re_detect_image(&self.img_cfg);
                    self.doc.cm_per_unit = prev_cm_per_unit;
                    self.sync_dimension_inputs();
                }
            });
        }
    }

    fn render_quote_panel(&mut self, ui: &mut egui::Ui, spec: &ProductEntry) {
        let lang = self.lang;
        let imp = self.dim_unit.is_imperial();

        ui.heading(tr(lang, "Product & Live Estimate (USD)", "款式与实时报价 (USD)"));
        ui.add_space(3.0);

        egui::Grid::new("product_selector_grid")
            .num_columns(2)
            .spacing([8.0, 5.0])
            .show(ui, |ui| {
                ui.label(tr(lang, "Product:", "基础款式:"));
                egui::ComboBox::from_id_salt("product_combo")
                    .width(290.0)
                    .selected_text(&spec.name)
                    .show_ui(ui, |ui| {
                        let mut last_group = String::new();
                        for (idx, p) in self.catalog.products.iter().enumerate() {
                            if p.group != last_group {
                                if !last_group.is_empty() {
                                    ui.separator();
                                }
                                if !p.group.is_empty() {
                                    ui.label(
                                        RichText::new(&p.group)
                                            .small()
                                            .strong()
                                            .color(Color32::LIGHT_BLUE),
                                    );
                                }
                                last_group = p.group.clone();
                            }
                            if ui.selectable_value(&mut self.product_idx, idx, &p.name).clicked() {
                                self.derivative_idx = 0;
                                self.thickness_idx = 0;
                            }
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Variant:", "衍生/子款:"));
                let cur_deriv = spec
                    .derivatives
                    .get(self.derivative_idx)
                    .map(|d| d.name.as_str())
                    .unwrap_or("Standard");
                egui::ComboBox::from_id_salt("deriv_combo")
                    .width(290.0)
                    .selected_text(cur_deriv)
                    .show_ui(ui, |ui| {
                        for (i, d) in spec.derivatives.iter().enumerate() {
                            let text = if d.note.is_empty() {
                                d.name.clone()
                            } else {
                                format!("{} ({})", d.name, d.note)
                            };
                            ui.selectable_value(&mut self.derivative_idx, i, text);
                        }
                    });
                ui.end_row();

                ui.label(tr(lang, "Depth:", "厚度:"));
                ui.horizontal(|ui| {
                    let cur_th = spec
                        .thicknesses
                        .get(self.thickness_idx)
                        .map(|s| s.as_str())
                        .unwrap_or("Standard");
                    egui::ComboBox::from_id_salt("thick_combo")
                        .width(140.0)
                        .selected_text(cur_th)
                        .show_ui(ui, |ui| {
                            for (i, t) in spec.thicknesses.iter().enumerate() {
                                ui.selectable_value(&mut self.thickness_idx, i, t);
                            }
                        });
                    if let Some(d) = spec.derivatives.get(self.derivative_idx) {
                        if d.thickness_delta_mm != 0 {
                            ui.label(
                                RichText::new(format!("({:+}mm)", d.thickness_delta_mm))
                                    .small()
                                    .color(Color32::YELLOW),
                            );
                        }
                    }
                });
                ui.end_row();

                if spec.pricing_mode.is_per_letter_size() {
                    ui.label(tr(lang, "Basis:", "计价基准:"));
                    ui.horizontal(|ui| {
                        ui.radio_value(
                            &mut self.size_basis,
                            SizeCalcBasis::MaxSide,
                            tr(lang, "Max Side", "最大边"),
                        );
                        ui.radio_value(
                            &mut self.size_basis,
                            SizeCalcBasis::Height,
                            tr(lang, "Height", "字高"),
                        );
                        ui.separator();
                        if imp {
                            ui.label(tr(lang, "Min (in):", "起步(in):"));
                            let mut min_in = self.min_billable_cm / CM_PER_INCH;
                            if ui
                                .add(
                                    egui::DragValue::new(&mut min_in)
                                        .speed(0.5)
                                        .range(0.0..=24.0)
                                        .fixed_decimals(1),
                                )
                                .on_hover_text(tr(
                                    lang,
                                    "0 = actual size; e.g. 4.0 means letters under 4\" bill at 4\"",
                                    "0=按实际尺寸；如填 4.0 表示不足 4 英寸按 4 英寸起步",
                                ))
                                .changed()
                            {
                                self.min_billable_cm = min_in * CM_PER_INCH;
                            }
                        } else {
                            ui.label(tr(lang, "Min (cm):", "起步(cm):"));
                            ui.add(
                                egui::DragValue::new(&mut self.min_billable_cm)
                                    .speed(0.5)
                                    .range(0.0..=50.0)
                                    .fixed_decimals(0),
                            )
                            .on_hover_text(tr(
                                lang,
                                "0 = actual size; e.g. 10 means letters under 10cm bill at 10cm",
                                "0=按实际尺寸；填10表示不足10cm按10cm起步算",
                            ));
                        }
                    });
                    ui.end_row();
                } else if spec.pricing_mode == PricingMode::TieredPieceUsd
                    && spec.has_control_box_option
                {
                    ui.label(tr(lang, "Add-on:", "配件选项:"));
                    ui.checkbox(
                        &mut self.include_control_box,
                        tr(
                            lang,
                            "Auto-add Control Box ($100/unit, 1 per 6 letters)",
                            "自动配控制盒 ($100/个，每6字配1个)",
                        ),
                    );
                    ui.end_row();
                } else if spec.pricing_mode == PricingMode::CustomUsd {
                    ui.label(tr(lang, "Unit Price:", "自定义单价:"));
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut self.custom_unit_price_usd)
                                .speed(0.25)
                                .range(0.0..=100000.0)
                                .prefix("$")
                                .fixed_decimals(2),
                        );
                        egui::ComboBox::from_id_salt("custom_unit_combo")
                            .width(90.0)
                            .selected_text(self.custom_unit.label())
                            .show_ui(ui, |ui| {
                                for u in [
                                    CustomUnit::PerInch,
                                    CustomUnit::PerFoot,
                                    CustomUnit::PerSqft,
                                    CustomUnit::PerCm,
                                    CustomUnit::PerMeter,
                                    CustomUnit::PerSqm,
                                    CustomUnit::PerPiece,
                                ] {
                                    ui.selectable_value(&mut self.custom_unit, u, u.label());
                                }
                            });
                    });
                    ui.end_row();
                }
            });

        ui.collapsing(tr(lang, "📋 Specs & Material Details", "📋 工艺参数与材质说明"), |ui| {
            if !spec.environment.is_empty() {
                ui.label(format!(
                    "• {}: {}",
                    tr(lang, "Environment", "推荐环境"),
                    spec.environment
                ));
            }
            if let Some(min_h) = spec.min_height_mm {
                ui.label(format!(
                    "• {}: {:.1}\" ({:.0} mm)",
                    tr(lang, "Min Height", "最小高度"),
                    min_h / 25.4,
                    min_h
                ));
            }
            if let Some(stroke) = spec.min_stroke_mm {
                ui.label(format!(
                    "• {}: ≥ {:.2}\" ({:.0} mm)",
                    tr(lang, "Min Stroke", "笔画限制"),
                    stroke / 25.4,
                    stroke
                ));
            }
            if !spec.material.is_empty() {
                ui.label(format!(
                    "• {}: {}",
                    tr(lang, "Material", "材质"),
                    spec.material
                ));
            }
            if !spec.install_methods.is_empty() {
                ui.label(format!(
                    "• {}: {}",
                    tr(lang, "Mounting", "安装方式"),
                    spec.install_methods
                ));
            }
            if !spec.notes.is_empty() {
                ui.label(
                    RichText::new(format!("• {}: {}", tr(lang, "Notes", "说明"), spec.notes))
                        .color(Color32::LIGHT_GREEN),
                );
            }
        });

        ui.separator();

        let inputs = self.current_quote_inputs();
        let params = QuoteParams {
            catalog: &self.catalog,
            product: spec,
            derivative_idx: self.derivative_idx,
            size_basis: self.size_basis,
            include_control_box: self.include_control_box,
            custom_unit: self.custom_unit,
            custom_unit_price_usd: self.custom_unit_price_usd,
            price_multiplier: self.price_multiplier,
            power_supply_usd: self.power_supply_usd,
            min_billable_cm: self.min_billable_cm,
            use_imperial: imp,
            lang,
        };
        let summary = calculate_quote(&inputs, &params);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if lang.is_en() {
                    format!("Items ({} selected)", summary.active_count)
                } else {
                    format!("字块明细 (已选 {} 项)", summary.active_count)
                })
                .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(tr(lang, "Clear", "清空")).clicked() {
                    self.doc.boxes.clear();
                }
                if ui.small_button(tr(lang, "Select All", "全选")).clicked() {
                    for b in &mut self.doc.boxes {
                        b.enabled = true;
                    }
                }
                if ui.small_button(tr(lang, "+ Add", "+ 添加")).clicked() {
                    self.add_manual_item();
                }
            });
        });

        let footer_h = if self.ai_last_reply.is_empty() { 215.0 } else { 255.0 };
        let table_h = (ui.available_height() - footer_h).max(110.0);

        let cm_u = self.doc.cm_per_unit;
        let mut to_remove: Option<usize> = None;

        egui::ScrollArea::vertical()
            .max_height(table_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.doc.boxes.is_empty() {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(tr(
                                lang,
                                "No items yet: drop a drawing/image or click \"+ Add\"",
                                "暂无明细：拖入图纸/图片，或点击「+ 添加」",
                            ))
                            .color(Color32::GRAY),
                        );
                    });
                    return;
                }

                let mut line_iter = summary.lines.iter();
                egui::Grid::new("items_table")
                    .striped(true)
                    .spacing([5.0, 3.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new(tr(lang, "On", "选")).strong());
                        ui.label(RichText::new(tr(lang, "Item", "名称")).strong());
                        if spec.pricing_mode.is_linear_path() {
                            ui.label(
                                RichText::new(if imp {
                                    tr(lang, "Len (ft)", "长度(ft)")
                                } else {
                                    tr(lang, "Len (m)", "长度(m)")
                                })
                                .strong(),
                            );
                        } else {
                            ui.label(
                                RichText::new(if imp {
                                    tr(lang, "W×H (in)", "宽×高(in)")
                                } else {
                                    tr(lang, "W×H (cm)", "宽×高(cm)")
                                })
                                .strong(),
                            );
                        }
                        ui.label(RichText::new(tr(lang, "Qty", "件")).strong());
                        ui.label(RichText::new(tr(lang, "Rate", "单价")).strong());
                        ui.label(RichText::new(tr(lang, "Subtotal", "小计")).strong());
                        ui.label("");
                        ui.end_row();

                        for (idx, b) in self.doc.boxes.iter_mut().enumerate() {
                            let line_res = if b.enabled { line_iter.next() } else { None };
                            ui.checkbox(&mut b.enabled, "");
                            ui.add(egui::TextEdit::singleline(&mut b.label).desired_width(64.0));

                            let w_cm = b.width_cm(cm_u);
                            let h_cm = b.height_cm(cm_u);
                            let p_m = b.path_length_m(cm_u);

                            if spec.pricing_mode.is_linear_path() {
                                if imp {
                                    let mut p_ft = p_m * FT_PER_METER;
                                    if ui
                                        .add(
                                            egui::DragValue::new(&mut p_ft)
                                                .speed(0.2)
                                                .range(0.05..=3000.0)
                                                .fixed_decimals(2),
                                        )
                                        .changed()
                                    {
                                        b.manual_override =
                                            Some((w_cm, h_cm, p_ft / FT_PER_METER));
                                    }
                                } else {
                                    let mut p_val = p_m;
                                    if ui
                                        .add(
                                            egui::DragValue::new(&mut p_val)
                                                .speed(0.1)
                                                .range(0.01..=1000.0)
                                                .fixed_decimals(2),
                                        )
                                        .changed()
                                    {
                                        b.manual_override = Some((w_cm, h_cm, p_val));
                                    }
                                }
                            } else if imp {
                                let mut w_in = w_cm / CM_PER_INCH;
                                let mut h_in = h_cm / CM_PER_INCH;
                                ui.horizontal(|ui| {
                                    let c1 = ui
                                        .add(
                                            egui::DragValue::new(&mut w_in)
                                                .speed(0.2)
                                                .range(0.1..=2000.0)
                                                .fixed_decimals(1),
                                        )
                                        .changed();
                                    ui.label("×");
                                    let c2 = ui
                                        .add(
                                            egui::DragValue::new(&mut h_in)
                                                .speed(0.2)
                                                .range(0.1..=2000.0)
                                                .fixed_decimals(1),
                                        )
                                        .changed();
                                    if c1 || c2 {
                                        b.manual_override = Some((
                                            w_in * CM_PER_INCH,
                                            h_in * CM_PER_INCH,
                                            p_m,
                                        ));
                                    }
                                });
                            } else {
                                let mut w_val = w_cm;
                                let mut h_val = h_cm;
                                ui.horizontal(|ui| {
                                    let c1 = ui
                                        .add(
                                            egui::DragValue::new(&mut w_val)
                                                .speed(0.5)
                                                .range(0.1..=5000.0)
                                                .fixed_decimals(1),
                                        )
                                        .changed();
                                    ui.label("×");
                                    let c2 = ui
                                        .add(
                                            egui::DragValue::new(&mut h_val)
                                                .speed(0.5)
                                                .range(0.1..=5000.0)
                                                .fixed_decimals(1),
                                        )
                                        .changed();
                                    if c1 || c2 {
                                        b.manual_override = Some((w_val, h_val, p_m));
                                    }
                                });
                            }

                            ui.add(egui::DragValue::new(&mut b.quantity).speed(0.2).range(1..=999));

                            if let Some(lr) = line_res {
                                let up_color = if b.product_override.is_some() {
                                    Color32::from_rgb(255, 190, 75)
                                } else {
                                    ui.visuals().text_color()
                                };
                                ui.menu_button(
                                    RichText::new(&lr.unit_price_text).small().color(up_color),
                                    |ui| {
                                        if ui
                                            .selectable_label(
                                                b.product_override.is_none(),
                                                tr(lang, "Follow Main Product", "跟随主款式"),
                                            )
                                            .clicked()
                                        {
                                            b.product_override = None;
                                            ui.close_menu();
                                        }
                                        ui.separator();
                                        for (pi, p) in self.catalog.products.iter().enumerate() {
                                            if ui
                                                .selectable_label(
                                                    b.product_override == Some(pi),
                                                    &p.name,
                                                )
                                                .clicked()
                                            {
                                                b.product_override = Some(pi);
                                                ui.close_menu();
                                            }
                                        }
                                    },
                                );
                                let sub_txt = format!("${:.2}", lr.subtotal_usd);
                                let resp = ui.label(RichText::new(sub_txt).strong());
                                if !lr.warnings.is_empty() {
                                    resp.on_hover_text(lr.warnings.join("\n"));
                                }
                            } else {
                                ui.label("-");
                                ui.label("-");
                            }

                            if ui.small_button("×").clicked() {
                                to_remove = Some(idx);
                            }
                            ui.end_row();
                        }
                    });
            });

        if let Some(idx) = to_remove {
            self.take_undo_snapshot();
            self.doc.boxes.remove(idx);
        }

        ui.separator();

        // Total USD summary card
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(32, 38, 48))
            .inner_margin(7.0)
            .show(ui, |ui| {
                if let Some(ref extra) = summary.extra_note {
                    ui.label(
                        RichText::new(format!(
                            "{}: {} → ${:.2}",
                            tr(lang, "Add-on", "附加"),
                            extra,
                            summary.extra_usd
                        ))
                        .small()
                        .color(Color32::LIGHT_BLUE),
                    );
                }
                for w in &summary.global_warnings {
                    ui.label(RichText::new(w).small().color(Color32::from_rgb(245, 200, 90)));
                }
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(lang, "Estimated Total:", "预估总价："))
                            .size(15.0)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(format!("$ {:.2} USD", summary.total_usd))
                            .size(22.0)
                            .strong()
                            .color(Color32::from_rgb(80, 235, 145)),
                    );
                });
                ui.horizontal(|ui| {
                    let thick_str = spec
                        .thicknesses
                        .get(self.thickness_idx)
                        .map(|s| s.as_str())
                        .unwrap_or("Standard");
                    if ui
                        .button(tr(lang, "📋 Copy Quote", "📋 复制报价单"))
                        .clicked()
                    {
                        let text =
                            format_quote_text(spec, self.derivative_idx, thick_str, &summary, lang);
                        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text)) {
                            Ok(_) => {
                                self.status_msg = tr(
                                    lang,
                                    "✅ Quote copied to clipboard",
                                    "✅ 报价单已复制到剪贴板",
                                )
                                .to_string()
                            }
                            Err(e) => {
                                self.status_msg = format!(
                                    "⚠ {}: {}",
                                    tr(lang, "Copy failed", "复制失败"),
                                    e
                                )
                            }
                        }
                    }
                    if ui
                        .button(tr(lang, "💾 Export CSV", "💾 导出 CSV"))
                        .clicked()
                    {
                        self.export_csv(spec, &summary);
                    }
                    if ui
                        .add_enabled(
                            summary.active_count > 0,
                            egui::Button::new(tr(lang, "➕ Add to Cart", "➕ 暂存到汇总")),
                        )
                        .on_hover_text(tr(
                            lang,
                            "Save this sign into the Multi-Sign Cart to combine multiple signs for one client",
                            "把当前图纸报价加入多项目汇总清单，方便同一客户多套招牌一起算总价",
                        ))
                        .clicked()
                    {
                        let pname = if self.doc.name.is_empty() {
                            format!(
                                "{} #{}",
                                tr(lang, "Sign", "项目"),
                                self.staged_projects.len() + 1
                            )
                        } else {
                            self.doc.name.clone()
                        };
                        let size_desc = if imp {
                            format!(
                                "{:.1}\"×{:.1}\"",
                                self.doc.total_content_width_cm() / CM_PER_INCH,
                                self.doc.total_content_height_cm() / CM_PER_INCH
                            )
                        } else {
                            format!(
                                "{:.0}×{:.0} cm",
                                self.doc.total_content_width_cm(),
                                self.doc.total_content_height_cm()
                            )
                        };
                        self.staged_projects.push(StagedProject {
                            name: pname.clone(),
                            product_name: spec.name.clone(),
                            size_desc,
                            active_count: summary.active_count,
                            total_usd: summary.total_usd,
                        });
                        self.status_msg = if lang.is_en() {
                            format!(
                                "✅ Added \"{}\" to Cart ({} signs total)",
                                pname,
                                self.staged_projects.len()
                            )
                        } else {
                            format!(
                                "✅ 已将「{}」加入汇总清单（共 {} 套招牌）",
                                pname,
                                self.staged_projects.len()
                            )
                        };
                    }
                });
            });

        ui.add_space(4.0);

        // AI Vision Check & Natural Language Quoting Bar
        egui::Frame::group(ui.style())
            .fill(Color32::from_rgb(26, 32, 42))
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let prof_name = self.active_profile().name;
                    ui.label(
                        RichText::new(format!(
                            "🤖 {} ({})",
                            tr(lang, "AI Assistant", "AI 调价"),
                            prof_name
                        ))
                        .small()
                        .strong()
                        .color(Color32::LIGHT_BLUE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !self.ai_history.is_empty(),
                                egui::Button::new(tr(lang, "New Chat", "新对话")),
                            )
                            .on_hover_text(tr(
                                lang,
                                "Reset AI conversation context",
                                "清空当前 AI 多轮上下文，重新开始对话",
                            ))
                            .clicked()
                        {
                            self.ai_history.clear();
                            self.ai_last_reply.clear();
                            self.status_msg = tr(
                                lang,
                                "AI chat context reset",
                                "已重置 AI 对话上下文",
                            )
                            .to_string();
                        }
                        if ui
                            .add_enabled(
                                self.undo_snapshot.is_some(),
                                egui::Button::new(tr(lang, "↩ Undo", "↩ 撤销")),
                            )
                            .on_hover_text(tr(lang, "Undo last change (Ctrl+Z)", "撤销上次修改 (Ctrl+Z)"))
                            .clicked()
                        {
                            self.restore_undo_snapshot();
                        }
                        if ui
                            .add_enabled(
                                !self.ai_busy && !self.doc.boxes.is_empty(),
                                egui::Button::new(tr(lang, "🔍 Vision Check", "🔍 看图核对纠偏")),
                            )
                            .on_hover_text(tr(
                                lang,
                                "Send numbered preview image to Vision AI to verify scale and filter out non-sign items",
                                "把带 #编号 的预览图发给视觉 AI，自动核对比例尺并剔除底板/支架/误框",
                            ))
                            .clicked()
                        {
                            self.trigger_ai_quote_prompt(
                                "Inspect the numbered drawing preview and item table: 1) Verify the current scale against any dimension callouts on the drawing (in/ft/mm/cm/m) and fix if off; 2) Disable only clearly non-fabricated items (background board, raceway bars, title blocks, red dimension text), NEVER disable ®/™ symbols, dots, punctuation, or logos; 3) Briefly summarize what you checked.".to_string(),
                            );
                        }
                    });
                });

                if !self.ai_last_reply.is_empty() {
                    egui::ScrollArea::vertical().max_height(64.0).show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&self.ai_last_reply)
                                    .small()
                                    .color(Color32::from_rgb(210, 235, 255)),
                            )
                            .wrap(),
                        );
                        if ui
                            .small_button(tr(lang, "📋 Copy AI Reply", "📋 复制 AI 回复"))
                            .clicked()
                        {
                            let _ = arboard::Clipboard::new()
                                .and_then(|mut cb| cb.set_text(self.ai_last_reply.clone()));
                        }
                    });
                }

                ui.horizontal(|ui| {
                    let resp = ui.add_enabled(
                        !self.ai_busy,
                        egui::TextEdit::singleline(&mut self.ai_input)
                            .hint_text(tr(
                                lang,
                                "e.g. Set width to 48 in / Switch to Halo-Lit / Markup 1.2 / Draft client email",
                                "输入要求，如：总宽改48英寸 / 改背光字 / 系数1.2 / 生成英文客户报价邮件",
                            ))
                            .desired_width(ui.available_width() - 62.0),
                    );
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let send_lbl = if self.ai_busy {
                        tr(lang, "Busy...", "处理中")
                    } else {
                        tr(lang, "Send", "发送")
                    };
                    let clicked = ui
                        .add_enabled(
                            !self.ai_busy && !self.ai_input.trim().is_empty(),
                            egui::Button::new(send_lbl),
                        )
                        .clicked();
                    if (enter || clicked) && !self.ai_input.trim().is_empty() {
                        let prompt = std::mem::take(&mut self.ai_input);
                        self.trigger_ai_quote_prompt(prompt);
                    }
                });
            });
    }

    fn render_price_table_window(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let mut open = self.show_price_table;
        egui::Window::new(tr(
            lang,
            "📖 USD Price Catalog Manager (Excel / CSV)",
            "📖 USD 价格表管理（支持导入 Excel / CSV）",
        ))
        .open(&mut open)
        .default_size([780.0, 520.0])
        .resizable(true)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(tr(lang, "📥 Import Catalog (Excel/CSV)", "📥 导入价格表 (Excel/CSV)"))
                    .on_hover_text(tr(
                        lang,
                        "Standard template imports instantly offline; custom sheets use AI parser",
                        "标准模板离线秒导；非标准原表自动调用 AI 解析",
                    ))
                    .clicked()
                {
                    self.trigger_import_price_table(false);
                }
                if ui
                    .add_enabled(
                        !self.ai_busy,
                        egui::Button::new(tr(lang, "🤖 AI Parse Raw Sheet", "🤖 AI 解析任意原始表格")),
                    )
                    .on_hover_text(tr(
                        lang,
                        "Parse any multi-sheet or custom-formatted Excel/CSV price list using AI",
                        "直接选择任意合并单元格/多Sheet的 Excel/CSV，让 AI 自动整理并预览确认",
                    ))
                    .clicked()
                {
                    self.trigger_import_price_table(true);
                }
                if ui
                    .button(tr(lang, "📤 Export CSV Template", "📤 导出标准模板 (CSV)"))
                    .clicked()
                {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name("SignQuoter_Price_Template.csv")
                        .add_filter("CSV Spreadsheet", &["csv"])
                        .save_file()
                    {
                        match self.catalog.export_csv(&path) {
                            Ok(_) => {
                                self.status_msg = format!(
                                    "✅ {}: {}",
                                    tr(lang, "Exported CSV template", "已导出价格表模板"),
                                    path.display()
                                )
                            }
                            Err(e) => {
                                self.status_msg = format!(
                                    "⚠ {}: {}",
                                    tr(lang, "Export failed", "导出失败"),
                                    e
                                )
                            }
                        }
                    }
                }
                if ui
                    .button(tr(lang, "🔄 Reset Defaults", "🔄 恢复内置默认"))
                    .clicked()
                {
                    self.catalog = PriceCatalog::reset_to_default();
                    self.product_idx = 0;
                    self.derivative_idx = 0;
                    self.status_msg = tr(
                        lang,
                        "✅ Restored built-in Global USD price catalog",
                        "✅ 已恢复内置 Global USD 默认价格表",
                    )
                    .to_string();
                }
            });

            ui.separator();

            egui::ScrollArea::vertical().show(ui, |ui| {
                egui::Grid::new("ref_price_table")
                    .striped(true)
                    .spacing([10.0, 5.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new(tr(lang, "Product", "款式")).strong());
                        ui.label(RichText::new(tr(lang, "Mode", "计价方式")).strong());
                        ui.label(RichText::new(tr(lang, "Env / Min H", "环境/最小高")).strong());
                        ui.label(RichText::new(tr(lang, "Pricing Tiers / Notes", "价格阶梯 / 说明")).strong());
                        ui.end_row();

                        for p in &self.catalog.products {
                            ui.label(&p.name);
                            ui.label(p.pricing_mode.as_str());
                            let min_h = p
                                .min_height_mm
                                .map(|v| format!("≥{:.1}\" ({:.0}mm)", v / 25.4, v))
                                .unwrap_or_else(|| "-".to_string());
                            ui.label(format!("{} / {}", p.environment, min_h));
                            let tier_desc = if !p.notes.is_empty() {
                                p.notes.clone()
                            } else {
                                p.tiers
                                    .iter()
                                    .map(|t| match t.max_val {
                                        Some(m) => format!("≤{:.0}: ${:.2}", m, t.unit_price),
                                        None => format!("Default: ${:.2}", t.unit_price),
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" / ")
                            };
                            ui.label(tier_desc);
                            ui.end_row();
                        }
                    });
            });
        });
        self.show_price_table = open;
    }

    fn render_api_settings_window(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let mut open = self.show_api_settings;
        let mut close_clicked = false;
        egui::Window::new(tr(
            lang,
            "🤖 AI / API Settings",
            "🤖 AI / API 设置（可随时切换）",
        ))
        .open(&mut open)
        .default_size([560.0, 370.0])
        .resizable(true)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(tr(lang, "Active Profile:", "当前 API:")).strong());
                let cur_name = self.active_profile().name;
                egui::ComboBox::from_id_salt("api_profile_combo")
                    .width(260.0)
                    .selected_text(cur_name)
                    .show_ui(ui, |ui| {
                        for (i, p) in self.api_profiles.iter().enumerate() {
                            if ui
                                .selectable_value(&mut self.active_profile_idx, i, &p.name)
                                .clicked()
                            {
                                self.api_test_msg.clear();
                                self.fetched_models.clear();
                                self.model_filter.clear();
                                self.persist_settings();
                            }
                        }
                    });
                if ui.small_button(tr(lang, "➕ Add", "➕ 新增")).clicked() {
                    self.api_profiles.push(ApiProfile {
                        name: format!("Custom API #{}", self.api_profiles.len() + 1),
                        base_url: "https://api.openai.com/v1".to_string(),
                        api_key: String::new(),
                        model: "gpt-4o-mini".to_string(),
                        supports_vision: true,
                    });
                    self.active_profile_idx = self.api_profiles.len() - 1;
                    self.persist_settings();
                }
                if self.api_profiles.len() > 1
                    && ui.small_button(tr(lang, "🗑 Delete", "🗑 删除")).clicked()
                {
                    self.api_profiles.remove(self.active_profile_idx);
                    if self.active_profile_idx >= self.api_profiles.len() {
                        self.active_profile_idx = self.api_profiles.len() - 1;
                    }
                    self.persist_settings();
                }
            });

            ui.separator();

            let mut changed = false;
            if let Some(prof) = self.api_profiles.get_mut(self.active_profile_idx) {
                egui::Grid::new("api_edit_grid")
                    .num_columns(2)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(tr(lang, "Profile Name:", "配置名称:"));
                        changed |= ui
                            .add(egui::TextEdit::singleline(&mut prof.name).desired_width(360.0))
                            .changed();
                        ui.end_row();

                        ui.label("Base URL:");
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut prof.base_url).desired_width(360.0),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("API Key:");
                        ui.horizontal(|ui| {
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut prof.api_key)
                                        .password(!self.show_api_key_plain)
                                        .desired_width(300.0),
                                )
                                .changed();
                            ui.checkbox(
                                &mut self.show_api_key_plain,
                                tr(lang, "Show", "显示"),
                            );
                        });
                        ui.end_row();

                        ui.label(tr(lang, "Model:", "模型名称:"));
                        ui.horizontal(|ui| {
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut prof.model).desired_width(240.0),
                                )
                                .changed();
                            if ui
                                .add_enabled(
                                    !self.ai_busy,
                                    egui::Button::new(tr(lang, "🔄 Fetch Models", "🔄 获取模型列表")),
                                )
                                .on_hover_text(tr(
                                    lang,
                                    "Query GET /models with this API key",
                                    "自动调用当前 Key 的 /models 接口拉取全部可用模型",
                                ))
                                .clicked()
                            {
                                let p_clone = prof.clone();
                                let (tx, rx) = mpsc::channel();
                                self.bg_rx = Some(rx);
                                self.ai_busy = true;
                                self.api_test_msg = tr(
                                    lang,
                                    "Fetching available models...",
                                    "正在获取可用模型列表...",
                                )
                                .to_string();
                                std::thread::spawn(move || {
                                    let _ = tx.send(BgTaskResult::AiModels(fetch_models(&p_clone)));
                                });
                            }
                        });
                        ui.end_row();

                        ui.label(tr(lang, "Vision:", "看图能力:"));
                        changed |= ui
                            .checkbox(
                                &mut prof.supports_vision,
                                tr(
                                    lang,
                                    "Supports Vision — attach numbered preview image to AI",
                                    "支持看图 (Vision) — 发送带 #编号 截图给 AI 核对",
                                ),
                            )
                            .changed();
                        ui.end_row();
                    });
            }

            if changed {
                self.persist_settings();
            }

            if !self.fetched_models.is_empty() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} ({}):",
                            tr(lang, "Available Models", "可用模型"),
                            self.fetched_models.len()
                        ))
                        .small()
                        .strong(),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.model_filter)
                            .hint_text(tr(
                                lang,
                                "Filter models (e.g. gpt / gemini / claude / vl)",
                                "输入关键字筛选，如 gpt / gemini / vl / deepseek",
                            ))
                            .desired_width(260.0),
                    );
                });
                let filter_low = self.model_filter.trim().to_lowercase();
                let mut picked: Option<String> = None;
                egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| {
                    let cur_model = self
                        .api_profiles
                        .get(self.active_profile_idx)
                        .map(|p| p.model.as_str())
                        .unwrap_or("");
                    for m in &self.fetched_models {
                        if !filter_low.is_empty() && !m.to_lowercase().contains(&filter_low) {
                            continue;
                        }
                        let selected = m == cur_model;
                        if ui.selectable_label(selected, m).clicked() {
                            picked = Some(m.clone());
                        }
                    }
                });
                if let Some(m) = picked {
                    if let Some(prof) = self.api_profiles.get_mut(self.active_profile_idx) {
                        prof.model = m;
                        self.persist_settings();
                    }
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.ai_busy,
                        egui::Button::new(tr(lang, "🧪 Test Connection", "🧪 测试连接")),
                    )
                    .clicked()
                {
                    let prof = self.active_profile();
                    let (tx, rx) = mpsc::channel();
                    self.bg_rx = Some(rx);
                    self.ai_busy = true;
                    self.api_test_msg =
                        tr(lang, "Testing connection...", "正在测试连接...").to_string();
                    std::thread::spawn(move || {
                        let _ = tx.send(BgTaskResult::AiTest(test_connection(&prof)));
                    });
                }
                if ui
                    .button(tr(lang, "💾 Save & Close", "💾 保存并关闭"))
                    .clicked()
                {
                    self.persist_settings();
                    close_clicked = true;
                }
            });

            if !self.api_test_msg.is_empty() {
                ui.add_space(4.0);
                let col = if self.api_test_msg.starts_with('✅') {
                    Color32::from_rgb(90, 230, 140)
                } else if self.api_test_msg.starts_with('⚠') {
                    Color32::from_rgb(255, 130, 100)
                } else {
                    Color32::LIGHT_BLUE
                };
                ui.label(RichText::new(&self.api_test_msg).color(col));
            }

            ui.add_space(6.0);
            ui.label(
                RichText::new(tr(
                    lang,
                    "Note: API keys are stored locally in sign_quoter_global_config.json next to the executable.",
                    "提示：API Key 仅保存在程序同目录 sign_quoter_global_config.json 中。",
                ))
                .small()
                .color(Color32::GRAY),
            );
        });
        self.show_api_settings = open && !close_clicked;
    }

    fn render_ai_catalog_preview_window(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let mut apply = false;
        let mut cancel = false;
        if let Some(ref cat) = self.pending_ai_catalog {
            egui::Window::new(tr(
                lang,
                "🤖 Review AI-Parsed Price Catalog",
                "🤖 AI 解析价格表预览确认",
            ))
            .default_size([620.0, 420.0])
            .resizable(true)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(if lang.is_en() {
                        format!(
                            "AI extracted {} products. Review below and click Apply & Save:",
                            cat.products.len()
                        )
                    } else {
                        format!(
                            "AI 已从表格中解析出 {} 个款式，请核对无误后点击「确认应用」：",
                            cat.products.len()
                        )
                    })
                    .strong(),
                );
                ui.separator();
                egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                    egui::Grid::new("ai_cat_preview")
                        .striped(true)
                        .spacing([10.0, 4.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new(tr(lang, "Product", "款式")).strong());
                            ui.label(RichText::new(tr(lang, "Mode", "计价方式")).strong());
                            ui.label(RichText::new(tr(lang, "Tiers", "单价阶梯")).strong());
                            ui.end_row();
                            for p in &cat.products {
                                ui.label(&p.name);
                                ui.label(p.pricing_mode.as_str());
                                let td = p
                                    .tiers
                                    .iter()
                                    .map(|t| match t.max_val {
                                        Some(m) => format!("≤{:.0}: ${:.2}", m, t.unit_price),
                                        None => format!("Default: ${:.2}", t.unit_price),
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" / ");
                                ui.label(if td.is_empty() { &p.notes } else { &td });
                                ui.end_row();
                            }
                        });
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .button(tr(lang, "✅ Apply & Save", "✅ 确认应用并保存"))
                        .clicked()
                    {
                        apply = true;
                    }
                    if ui.button(tr(lang, "Cancel", "取消")).clicked() {
                        cancel = true;
                    }
                });
            });
        }
        if apply {
            if let Some(cat) = self.pending_ai_catalog.take() {
                let n = cat.products.len();
                self.catalog = cat;
                self.product_idx = 0;
                self.derivative_idx = 0;
                let _ = self.catalog.save_to_disk();
                self.status_msg = if lang.is_en() {
                    format!("✅ Applied & saved AI price catalog ({} products)", n)
                } else {
                    format!("✅ 已应用并保存 AI 解析的新价格表（共 {} 个款式）", n)
                };
            }
        } else if cancel {
            self.pending_ai_catalog = None;
        }
    }

    fn render_cart_window(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        let mut open = self.show_cart_window;
        let mut remove_idx: Option<usize> = None;
        let mut clear_all = false;
        let mut copy_all = false;

        egui::Window::new(tr(
            lang,
            "🧾 Multi-Sign Quote Summary",
            "🧾 多项目汇总报价清单",
        ))
        .open(&mut open)
        .default_size([560.0, 340.0])
        .resizable(true)
        .show(ctx, |ui| {
            if self.staged_projects.is_empty() {
                ui.label(
                    RichText::new(tr(
                        lang,
                        "Cart is empty: click \"➕ Add to Cart\" on the right panel to combine multiple signs.",
                        "清单为空：在右侧点击「➕ 暂存到汇总」即可加入多个招牌一起汇总报价。",
                    ))
                    .color(Color32::GRAY),
                );
                return;
            }

            let mut sum_usd = 0.0;
            egui::ScrollArea::vertical().max_height(210.0).show(ui, |ui| {
                egui::Grid::new("cart_grid")
                    .striped(true)
                    .spacing([10.0, 5.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new("#").strong());
                        ui.label(RichText::new(tr(lang, "Sign / File", "项目/图纸")).strong());
                        ui.label(RichText::new(tr(lang, "Product", "款式")).strong());
                        ui.label(RichText::new(tr(lang, "Overall Size", "整体尺寸")).strong());
                        ui.label(RichText::new(tr(lang, "Subtotal (USD)", "小计 (USD)")).strong());
                        ui.label("");
                        ui.end_row();

                        for (i, sp) in self.staged_projects.iter().enumerate() {
                            sum_usd += sp.total_usd;
                            ui.label(format!("{}", i + 1));
                            ui.label(&sp.name);
                            ui.label(&sp.product_name);
                            ui.label(&sp.size_desc);
                            ui.label(format!("${:.2}", sp.total_usd));
                            if ui.small_button("×").clicked() {
                                remove_idx = Some(i);
                            }
                            ui.end_row();
                        }
                    });
            });

            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(tr(lang, "Grand Total:", "多项目合计："))
                        .size(15.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(format!("$ {:.2} USD", sum_usd))
                        .size(19.0)
                        .strong()
                        .color(Color32::from_rgb(80, 235, 145)),
                );
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .button(tr(lang, "📋 Copy Combined Quote", "📋 复制全部汇总报价"))
                    .clicked()
                {
                    copy_all = true;
                }
                if ui
                    .button(tr(lang, "🗑 Clear Cart", "🗑 清空清单"))
                    .clicked()
                {
                    clear_all = true;
                }
            });
        });

        if let Some(i) = remove_idx {
            self.staged_projects.remove(i);
        }
        if clear_all {
            self.staged_projects.clear();
        }
        if copy_all && !self.staged_projects.is_empty() {
            let mut txt = String::from(tr(
                lang,
                "=== MULTI-SIGN QUOTATION SUMMARY ===\n----------------------------\n",
                "【多项目广告字汇总报价单 (USD)】\n----------------------------\n",
            ));
            let mut su = 0.0;
            for (i, sp) in self.staged_projects.iter().enumerate() {
                su += sp.total_usd;
                txt.push_str(&format!(
                    "{}. {} | {} | {} ({} items) => ${:.2} USD\n",
                    i + 1,
                    sp.name,
                    sp.product_name,
                    sp.size_desc,
                    sp.active_count,
                    sp.total_usd
                ));
            }
            txt.push_str("----------------------------\n");
            txt.push_str(&format!(
                "{} ({}): ${:.2} USD\n",
                tr(lang, "Grand Total", "总计"),
                if lang.is_en() {
                    format!("{} signs", self.staged_projects.len())
                } else {
                    format!("{} 套招牌", self.staged_projects.len())
                },
                su
            ));
            match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(txt)) {
                Ok(_) => {
                    self.status_msg = tr(
                        lang,
                        "✅ Combined quote copied to clipboard",
                        "✅ 多项目汇总报价已复制到剪贴板",
                    )
                    .to_string()
                }
                Err(e) => {
                    self.status_msg = format!(
                        "⚠ {}: {}",
                        tr(lang, "Copy failed", "复制失败"),
                        e
                    )
                }
            }
        }
        self.show_cart_window = open;
    }

    fn render_contact_window(&mut self, ctx: &egui::Context) {
        const AUTHOR_EMAIL: &str = "tangcu.xuan@gmail.com";
        let lang = self.lang;
        let mut open = self.show_contact_window;
        let mut close_clicked = false;

        egui::Window::new(tr(
            lang,
            "Contact Author & Feedback",
            "联系作者 / 意见反馈",
        ))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .auto_sized()
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .frame(
            egui::Frame::window(&ctx.style())
                .inner_margin(egui::Margin::same(18))
                .corner_radius(egui::CornerRadius::same(10)),
        )
        .show(ctx, |ui| {
            ui.set_width(390.0);

            ui.label(
                RichText::new(tr(
                    lang,
                    "Feedback & Suggestions",
                    "欢迎提出修改意见与建议",
                ))
                .size(16.0)
                .strong()
                .color(Color32::from_rgb(235, 240, 248)),
            );
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(tr(
                        lang,
                        "Have ideas, feature requests, or bug reports? Send an email anytime — your feedback helps make SignQuoter Global better.",
                        "如果您有任何修改意见、功能需求或使用问题，欢迎随时发邮件联系作者，每一条反馈都会认真查看。",
                    ))
                    .size(13.0)
                    .color(Color32::from_rgb(175, 185, 200)),
                )
                .wrap(),
            );

            ui.add_space(14.0);

            egui::Frame::new()
                .fill(Color32::from_rgb(24, 30, 40))
                .stroke(Stroke::new(1.0, Color32::from_rgb(58, 76, 102)))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(14, 11))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(tr(lang, "EMAIL", "联系邮箱"))
                                    .size(10.5)
                                    .strong()
                                    .color(Color32::from_rgb(130, 145, 168)),
                            );
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(AUTHOR_EMAIL)
                                    .monospace()
                                    .size(14.5)
                                    .strong()
                                    .color(Color32::from_rgb(110, 210, 255)),
                            );
                        });

                        ui.add_space((ui.available_width() - 104.0).max(12.0));

                        let (btn_text, btn_fill) = if self.contact_copied_hint {
                            (
                                tr(lang, "Copied!", "已复制!"),
                                Color32::from_rgb(38, 138, 86),
                            )
                        } else {
                            (
                                tr(lang, "Copy Email", "一键复制"),
                                Color32::from_rgb(44, 110, 205),
                            )
                        };
                        let copy_btn = egui::Button::new(
                            RichText::new(btn_text).strong().color(Color32::WHITE),
                        )
                        .fill(btn_fill)
                        .corner_radius(egui::CornerRadius::same(6))
                        .min_size(Vec2::new(96.0, 32.0));

                        if ui.add(copy_btn).clicked() {
                            match arboard::Clipboard::new()
                                .and_then(|mut cb| cb.set_text(AUTHOR_EMAIL.to_string()))
                            {
                                Ok(_) => {
                                    self.contact_copied_hint = true;
                                    self.status_msg = format!(
                                        "✅ {}: {}",
                                        tr(
                                            lang,
                                            "Copied email to clipboard",
                                            "已复制作者邮箱到剪贴板"
                                        ),
                                        AUTHOR_EMAIL
                                    );
                                }
                                Err(e) => {
                                    self.status_msg = format!(
                                        "⚠ {}: {}",
                                        tr(lang, "Copy failed", "复制失败"),
                                        e
                                    );
                                }
                            }
                        }
                    });
                });

            ui.add_space(14.0);

            ui.horizontal(|ui| {
                if self.contact_copied_hint {
                    ui.label(
                        RichText::new(tr(
                            lang,
                            "Email copied to clipboard.",
                            "邮箱已复制到剪贴板。",
                        ))
                        .small()
                        .color(Color32::from_rgb(90, 230, 140)),
                    );
                }
                ui.add_space((ui.available_width() - 68.0).max(0.0));
                if ui
                    .add(
                        egui::Button::new(tr(lang, "Close", "关闭"))
                            .min_size(Vec2::new(68.0, 28.0))
                            .corner_radius(egui::CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    close_clicked = true;
                }
            });
        });

        self.show_contact_window = open && !close_clicked;
    }
}

fn downsample_for_texture(w: usize, h: usize, rgba: &[u8], max_dim: usize) -> (usize, usize, Vec<u8>) {
    if w <= max_dim && h <= max_dim {
        return (w, h, rgba.to_vec());
    }
    let scale = (max_dim as f64) / (w.max(h) as f64);
    let nw = ((w as f64 * scale).round() as usize).max(1);
    let nh = ((h as f64 * scale).round() as usize).max(1);
    let mut out = vec![0u8; nw * nh * 4];
    for ny in 0..nh {
        let oy = ((ny as f64 / scale) as usize).min(h - 1);
        for nx in 0..nw {
            let ox = ((nx as f64 / scale) as usize).min(w - 1);
            let src = (oy * w + ox) * 4;
            let dst = (ny * nw + nx) * 4;
            out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
        }
    }
    (nw, nh, out)
}

/// Keep default crisp Latin font first, and append system CJK font as fallback for EN/中文 toggle
fn setup_global_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "system_cjk".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("system_cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("system_cjk".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
}
