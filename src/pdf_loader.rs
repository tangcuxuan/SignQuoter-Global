use std::path::Path;
use std::sync::Arc;

use hayro::hayro_interpret::font::GlyphRun;
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, FillRule, Image,
    ImageDrawProps, InterpreterCache, InterpreterSettings, Paint, SoftMask,
};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::{Affine, BezPath, PathEl, Rect, Shape, Stroke as KurboStroke};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::color::{AlphaColor, Srgb};
use hayro::vello_cpu::peniko::Fill;
use hayro::vello_cpu::{Pixmap, RenderContext};
use hayro::{PixmapSettings, RenderCache, RenderSettings};

#[derive(Debug, Clone)]
pub struct PdfOpExactRect {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

#[derive(Debug, Clone)]
pub struct PdfColorAlphaMask {
    pub color: [u8; 3],
    /// 单通道 alpha 掩膜 (width * height 字节)，仅包含该颜色层的纯净矢量图形
    pub alpha: Vec<u8>,
    /// 该颜色层内每条矢量路径的精确浮点包围盒（用于消除像素取整误差，精确到 0.01mm）
    pub exact_op_rects: Vec<PdfOpExactRect>,
}

pub struct RenderedPdfPage {
    pub width: usize,
    pub height: usize,
    /// 用于画布展示的完整 PDF 渲染图（含底图、标注线、文字等全部视觉内容）
    pub rgba: Vec<u8>,
    /// 合并所有颜色的纯净矢量掩膜（当用户勾选「异色相连合并」时使用）
    pub clean_vector_rgba: Option<Vec<u8>>,
    /// 按颜色分层的纯净矢量掩膜（默认使用：同色相连合为 1 块，异色拼接 100% 干净分开，零抗锯齿串色）
    pub per_color_masks: Vec<PdfColorAlphaMask>,
    /// PDF 页面真实物理宽度（厘米），1 pt = 2.54 / 72 cm（已结合图上 m/cm/mm 标注自动校正比例）
    pub page_width_cm: f64,
    /// 若从 PDF 标注文字自动识别并校正了比例尺（如 900 cm -> 1:10），给出提示
    pub auto_scale_note: Option<String>,
    pub page_count: u32,
}

enum VectorOpKind {
    Fill(Fill),
    Stroke(f64),
}

struct VectorOp {
    path: BezPath,
    color: [u8; 3],
    kind: VectorOpKind,
    sub_rects: Vec<PdfOpExactRect>,
}

struct PureVectorCollectorDevice {
    page_w: f64,
    page_h: f64,
    ops: Vec<VectorOp>,
    /// 收集 PDF 中红色标注线的长度（像素），用于与标注文字比对自动算出 1:10 等缩印比例
    red_dim_lines_px: Vec<f64>,
    /// 收集 PDF 文本流中的文字片段，用于离线自动分辨 m / cm / mm 标注
    text_runs: Vec<String>,
}

impl PureVectorCollectorDevice {
    fn new(w: u16, h: u16) -> Self {
        Self {
            page_w: w as f64,
            page_h: h as f64,
            ops: Vec::new(),
            red_dim_lines_px: Vec::new(),
            text_runs: Vec::new(),
        }
    }

    fn extract_color(paint: &Paint<'_>) -> Option<[u8; 3]> {
        match paint {
            Paint::Color(c) => {
                let rgba = c.to_rgba().to_rgba8();
                if rgba[3] < 30 || (rgba[0] > 246 && rgba[1] > 246 && rgba[2] > 246) {
                    None
                } else {
                    Some([rgba[0], rgba[1], rgba[2]])
                }
            }
            Paint::Pattern(_) => Some([60, 120, 190]),
        }
    }

    fn rasterize_masks(self, w: u16, h: u16) -> (Option<Vec<u8>>, Vec<PdfColorAlphaMask>) {
        if self.ops.is_empty() {
            return (None, Vec::new());
        }

        // 1. 生成合并版纯净 RGBA 掩膜（供「异色相连合并」模式使用）
        let mut all_ctx = RenderContext::new(w, h);
        for op in &self.ops {
            draw_op(&mut all_ctx, op);
        }
        all_ctx.flush();
        let mut all_pixmap = Pixmap::new(w, h);
        all_ctx.render_with(
            &mut all_pixmap,
            &mut hayro::vello_cpu::Resources::default(),
            hayro::vello_cpu::RasterizerSettings::default(),
        );
        let mut clean_rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for px in all_pixmap.data() {
            if px.a > 0 && px.a < 255 {
                let a = px.a as f32 / 255.0;
                clean_rgba.push(((px.r as f32 / a).min(255.0)) as u8);
                clean_rgba.push(((px.g as f32 / a).min(255.0)) as u8);
                clean_rgba.push(((px.b as f32 / a).min(255.0)) as u8);
                clean_rgba.push(px.a);
            } else {
                clean_rgba.push(px.r);
                clean_rgba.push(px.g);
                clean_rgba.push(px.b);
                clean_rgba.push(px.a);
            }
        }

        // 2. 按颜色聚类分组（相似色归入同一色层，容差约 45），分别渲染独立单通道掩膜
        let mut groups: Vec<([u8; 3], Vec<usize>)> = Vec::new();
        let tol_sq: i32 = 45 * 45 * 3;
        for (idx, op) in self.ops.iter().enumerate() {
            let [r, g, b] = op.color;
            let mut matched = None;
            for (gi, (gc, _)) in groups.iter().enumerate() {
                let dr = r as i32 - gc[0] as i32;
                let dg = g as i32 - gc[1] as i32;
                let db = b as i32 - gc[2] as i32;
                if dr * dr + dg * dg + db * db <= tol_sq {
                    matched = Some(gi);
                    break;
                }
            }
            if let Some(gi) = matched {
                groups[gi].1.push(idx);
            } else if groups.len() < 16 {
                groups.push((op.color, vec![idx]));
            } else {
                // 超出 16 种颜色时归并到最接近色层，防止渐变/彩图消耗过多内存
                let best = groups
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (gc, _))| {
                        let dr = r as i32 - gc[0] as i32;
                        let dg = g as i32 - gc[1] as i32;
                        let db = b as i32 - gc[2] as i32;
                        dr * dr + dg * dg + db * db
                    })
                    .map(|(gi, _)| gi)
                    .unwrap_or(0);
                groups[best].1.push(idx);
            }
        }

        let mut per_color_masks = Vec::with_capacity(groups.len());
        let mut resources = hayro::vello_cpu::Resources::default();
        let rsettings = hayro::vello_cpu::RasterizerSettings::default();
        let mut pm = Pixmap::new(w, h);
        for (color, indices) in groups {
            let mut ctx = RenderContext::new(w, h);
            let mut exact_op_rects = Vec::new();
            for idx in indices {
                let op = &self.ops[idx];
                draw_op(&mut ctx, op);
                exact_op_rects.extend(op.sub_rects.iter().cloned());
            }
            ctx.flush();
            ctx.render_with(&mut pm, &mut resources, rsettings);
            let alpha: Vec<u8> = pm.data().iter().map(|px| px.a).collect();
            per_color_masks.push(PdfColorAlphaMask {
                color,
                alpha,
                exact_op_rects,
            });
        }

        (Some(clean_rgba), per_color_masks)
    }
}

fn draw_op(ctx: &mut RenderContext, op: &VectorOp) {
    let [r, g, b] = op.color;
    ctx.set_transform(Affine::IDENTITY);
    ctx.set_paint(AlphaColor::<Srgb>::from_rgb8(r, g, b));
    match op.kind {
        VectorOpKind::Fill(fr) => {
            ctx.set_fill_rule(fr);
            ctx.fill_path(&op.path);
        }
        VectorOpKind::Stroke(width) => {
            ctx.set_stroke(KurboStroke::new(width));
            ctx.stroke_path(&op.path);
        }
    }
}

impl<'a> Device<'a> for PureVectorCollectorDevice {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        let Some([r, g, b]) = Self::extract_color(&props.paint) else {
            return;
        };

        let mut tpath = path.clone();
        tpath.apply_affine(props.transform);

        match draw_mode {
            DrawMode::Fill(fr) | DrawMode::FillAndStroke(fr, _) => {
                let fill_rule = match fr {
                    FillRule::NonZero => Fill::NonZero,
                    FillRule::EvenOdd => Fill::EvenOdd,
                };
                let subpaths = split_subpaths(&tpath);
                let mut kept = BezPath::new();
                let mut sub_rects = Vec::new();
                for sp in subpaths {
                    let bb = sp.bounding_box();
                    let w = bb.width();
                    let h = bb.height();
                    if w < 1.0 && h < 1.0 {
                        continue;
                    }
                    if w > self.page_w * 0.92 && h > self.page_h * 0.92 {
                        continue;
                    }
                    let min_side = w.min(h);
                    let max_side = w.max(h);
                    if (min_side <= 2.5 && max_side >= 20.0) || (max_side / min_side.max(0.1) > 28.0)
                    {
                        continue;
                    }
                    sub_rects.push(PdfOpExactRect {
                        min_x: bb.x0.clamp(0.0, self.page_w),
                        min_y: bb.y0.clamp(0.0, self.page_h),
                        max_x: bb.x1.clamp(0.0, self.page_w),
                        max_y: bb.y1.clamp(0.0, self.page_h),
                    });
                    for el in sp.elements() {
                        kept.push(*el);
                    }
                }
                if !kept.elements().is_empty() {
                    self.ops.push(VectorOp {
                        path: kept,
                        color: [r, g, b],
                        kind: VectorOpKind::Fill(fill_rule),
                        sub_rects,
                    });
                }
            }
            DrawMode::Stroke(sp) => {
                // 过滤红色标注线与极细辅助线；保留粗非红色描边图形（例如 ® 的蓝色外圈）
                let is_red = r > 130
                    && (r as i32 - g as i32) > 55
                    && (r as i32 - b as i32) > 45
                    && (g as i32 - b as i32) < 40;
                let bb = tpath.bounding_box();
                let w = bb.width();
                let h = bb.height();
                if is_red {
                    let len = w.max(h);
                    if len >= 20.0 && w.min(h) <= 18.0 {
                        self.red_dim_lines_px.push(len);
                    }
                    return;
                }
                let coeffs = props.transform.as_coeffs();
                let sx = (coeffs[0] * coeffs[0] + coeffs[1] * coeffs[1]).sqrt();
                let sy = (coeffs[2] * coeffs[2] + coeffs[3] * coeffs[3]).sqrt();
                let avg_scale = ((sx + sy) * 0.5).max(0.01);
                let eff_width = (sp.line_width as f64) * avg_scale;
                if eff_width < 2.2 {
                    return;
                }
                if (w > self.page_w * 0.92 && h > self.page_h * 0.92)
                    || (w.min(h) <= 2.5 && w.max(h) >= 20.0)
                {
                    return;
                }
                let pad = eff_width * 0.5;
                let sub_rects = vec![PdfOpExactRect {
                    min_x: (bb.x0 - pad).clamp(0.0, self.page_w),
                    min_y: (bb.y0 - pad).clamp(0.0, self.page_h),
                    max_x: (bb.x1 + pad).clamp(0.0, self.page_w),
                    max_y: (bb.y1 + pad).clamp(0.0, self.page_h),
                }];
                self.ops.push(VectorOp {
                    path: tpath,
                    color: [r, g, b],
                    kind: VectorOpKind::Stroke(eff_width),
                    sub_rects,
                });
            }
            DrawMode::Invisible => {}
        }
    }

    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    // 读取未转曲标注文字中的 m / cm / mm 尺寸数字（不绘制到字块掩膜里，仅用于自动校准比例尺）
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
        let mut s = String::new();
        for g in run.glyphs() {
            if let Some(u) = g.as_unicode() {
                match u {
                    BfString::Char(c) => s.push(c),
                    BfString::String(st) => s.push_str(&st),
                }
            } else {
                let code = g.char_code();
                if (0x20..=0x7E).contains(&code) {
                    s.push((code as u8) as char);
                }
            }
        }
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            self.text_runs.push(trimmed.to_string());
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

fn split_subpaths(path: &BezPath) -> Vec<BezPath> {
    let mut out = Vec::new();
    let mut cur = BezPath::new();
    for el in path.elements() {
        if matches!(el, PathEl::MoveTo(_)) && !cur.elements().is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.push(*el);
    }
    if !cur.elements().is_empty() {
        out.push(cur);
    }
    out
}

/// Pure-Rust PDF renderer + per-color vector masks (with panic protection)
pub fn render_pdf_page(path: &Path, page_index: u32) -> Result<RenderedPdfPage, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read PDF file: {}", e))?;
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        render_pdf_page_inner(bytes, page_index)
    }));
    match res {
        Ok(inner) => inner,
        Err(_) => Err("This PDF page contains unsupported vector/font commands and was safely intercepted (try saving as PNG/JPG or paste screenshot with Ctrl+V)".to_string()),
    }
}

fn render_pdf_page_inner(bytes: Vec<u8>, page_index: u32) -> Result<RenderedPdfPage, String> {
    let pdf = Pdf::new(Arc::new(bytes))
        .map_err(|e| format!("Failed to parse PDF (may be encrypted or unsupported): {:?}", e))?;

    let pages = pdf.pages();
    let page_count = pages.len() as u32;
    if page_count == 0 {
        return Err("PDF document has no displayable pages".to_string());
    }

    let safe_idx = (page_index.min(page_count - 1)) as usize;
    let page = &pages[safe_idx];

    let (pt_w, pt_h) = page.render_dimensions();
    let pt_w_f64 = (pt_w as f64).max(1.0);
    // PDF 标准点：1 inch = 72 pt = 2.54 cm
    let page_width_cm = pt_w_f64 * 2.54 / 72.0;

    // 较长边严格限制在 2000px 以内
    let max_pt = pt_w.max(pt_h).max(1.0);
    let scale = (2000.0_f32 / max_pt).clamp(0.01, 3.0);

    let interpreter_settings = InterpreterSettings::default();
    let cache = RenderCache::new();
    let pixmap = hayro::render(
        page,
        &cache,
        &interpreter_settings,
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );

    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    if w == 0 || h == 0 {
        return Err("PDF page rendered empty".to_string());
    }

    // 构建按颜色分层的纯净矢量掩膜
    let transform = Affine::scale_non_uniform(scale as f64, scale as f64)
        * page.initial_transform(true).to_kurbo();
    let target_rect = Rect::new(0.0, 0.0, w as f64, h as f64);
    let interp_cache = InterpreterCache::new();
    let mut state = Context::new(
        transform,
        target_rect,
        &interp_cache,
        page.xref(),
        interpreter_settings,
    );
    let mut collector = PureVectorCollectorDevice::new(w as u16, h as u16);
    interpret_page(page, &mut state, &mut collector);

    let raw_cm_per_px = page_width_cm / (w.max(1) as f64);
    let (scale_mult, auto_scale_note) = infer_auto_scale_from_dimensions(
        &collector.text_runs,
        &collector.red_dim_lines_px,
        raw_cm_per_px,
    );
    let calibrated_page_width_cm = page_width_cm * scale_mult;

    let (clean_vector_rgba, per_color_masks) = collector.rasterize_masks(w as u16, h as u16);

    let mut rgba = Vec::with_capacity(w * h * 4);
    for px in pixmap.data() {
        rgba.push(px.r);
        rgba.push(px.g);
        rgba.push(px.b);
        rgba.push(px.a);
    }

    Ok(RenderedPdfPage {
        width: w,
        height: h,
        rgba,
        clean_vector_rgba,
        per_color_masks,
        page_width_cm: calibrated_page_width_cm,
        auto_scale_note,
        page_count,
    })
}

/// Parse dimension annotations (mm / cm / m / in / inch / " / ft / feet / ') into cm
fn parse_dimension_labels_cm(texts: &[String]) -> Vec<(f64, String)> {
    let mut found = Vec::new();
    let joined = texts.join(" ");
    let bytes = joined.as_bytes();
    let n = bytes.len();
    let mut i = 0;

    while i < n {
        if bytes[i].is_ascii_digit() {
            let num_start = i;
            let mut dot_seen = false;
            while i < n && (bytes[i].is_ascii_digit() || (bytes[i] == b'.' && !dot_seen)) {
                if bytes[i] == b'.' {
                    dot_seen = true;
                }
                i += 1;
            }
            let num_str = &joined[num_start..i];
            let mut u_start = i;
            while u_start < n && bytes[u_start] == b' ' {
                u_start += 1;
            }
            let rest_low = joined[u_start..].to_lowercase();
            let alpha_at = |idx: usize| -> bool {
                rest_low
                    .as_bytes()
                    .get(idx)
                    .map(|b| b.is_ascii_alphabetic())
                    .unwrap_or(false)
            };
            let (unit_cm_factor, unit_lbl, unit_len) = if rest_low.starts_with("mm") && !alpha_at(2) {
                (Some(0.1), "mm", 2)
            } else if rest_low.starts_with("cm") && !alpha_at(2) {
                (Some(1.0), "cm", 2)
            } else if rest_low.starts_with("inches") && !alpha_at(6) {
                (Some(2.54), "in", 6)
            } else if rest_low.starts_with("inch") && !alpha_at(4) {
                (Some(2.54), "in", 4)
            } else if rest_low.starts_with("in") && !alpha_at(2) {
                (Some(2.54), "in", 2)
            } else if rest_low.starts_with('"') {
                (Some(2.54), "\"", 1)
            } else if rest_low.starts_with("feet") && !alpha_at(4) {
                (Some(30.48), "ft", 4)
            } else if rest_low.starts_with("ft") && !alpha_at(2) {
                (Some(30.48), "ft", 2)
            } else if rest_low.starts_with('\'') {
                (Some(30.48), "'", 1)
            } else if rest_low.starts_with('m') && !alpha_at(1) {
                (Some(100.0), "m", 1)
            } else {
                (None, "", 0)
            };

            if let (Some(factor), Ok(val)) = (unit_cm_factor, num_str.parse::<f64>()) {
                if val > 0.0 && val < 100000.0 {
                    found.push((val * factor, format!("{} {}", num_str, unit_lbl)));
                    i = u_start + unit_len;
                    continue;
                }
            }
        } else {
            i += 1;
        }
    }
    found
}

/// Infer drawing scale (e.g. 1:10) by matching PDF dimension labels against the longest red dimension line
fn infer_auto_scale_from_dimensions(
    texts: &[String],
    red_lines_px: &[f64],
    raw_cm_per_px: f64,
) -> (f64, Option<String>) {
    let dims = parse_dimension_labels_cm(texts);
    if dims.is_empty() || red_lines_px.is_empty() || raw_cm_per_px <= 0.0 {
        return (1.0, None);
    }

    let Some((max_dim_cm, max_label)) = dims
        .iter()
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .cloned()
    else {
        return (1.0, None);
    };

    let max_line_px = red_lines_px
        .iter()
        .copied()
        .fold(0.0_f64, f64::max);
    let max_line_raw_cm = max_line_px * raw_cm_per_px;
    if max_line_raw_cm < 1.0 {
        return (1.0, None);
    }

    let raw_ratio = max_dim_cm / max_line_raw_cm;
    if (0.85..=1.18).contains(&raw_ratio) {
        return (1.0, None);
    }

    let std_scales = [0.1, 0.2, 0.5, 2.0, 4.0, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0];
    for &s in &std_scales {
        if ((raw_ratio - s) / s).abs() <= 0.12 {
            let note = if s >= 1.0 {
                format!("Auto-calibrated scale 1:{:.0} from callout \"{}\"", s, max_label)
            } else {
                format!("Auto-calibrated scale {:.1}× from callout \"{}\"", s, max_label)
            };
            return (s, Some(note));
        }
    }

    if (0.05..=200.0).contains(&raw_ratio) {
        let note = format!(
            "Auto-calibrated scale {:.2}× from callout \"{}\"",
            raw_ratio, max_label
        );
        return (raw_ratio, Some(note));
    }

    (1.0, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_and_per_color_vector_masks() {
        // 标准 200x100 pt 单页 PDF：含浅蓝和深蓝 2 个相邻矩形 + 1 条红色描边标注线
        // 按颜色分层掩膜应分出 2 个独立色层（浅蓝层 & 深蓝层），红线被完全忽略
        let pdf_bytes = b"%PDF-1.4\n\
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Count 1/Kids[3 0 R]>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R>>endobj\n\
4 0 obj<</Length 97>>stream\n\
0 0.7 1.0 rg 20 20 30 60 re f\n\
0 0.2 0.6 rg 50 20 30 60 re f\n\
1 0 0 RG 1 w 20 10 m 80 10 l S\n\
endstream endobj\n\
xref\n\
0 5\n\
0000000000 65535 f \n\
0000000009 00000 n \n\
0000000054 00000 n \n\
0000000105 00000 n \n\
0000000180 00000 n \n\
trailer<</Size 5/Root 1 0 R>>\n\
startxref\n\
327\n\
%%EOF\n";
        let tmp = std::env::temp_dir().join("sign_quoter_per_color_test.pdf");
        std::fs::write(&tmp, pdf_bytes).unwrap();
        let res = render_pdf_page(&tmp, 0);
        let _ = std::fs::remove_file(&tmp);
        let page = res.expect("PDF 按颜色分层掩膜渲染应成功");
        assert_eq!(page.page_count, 1);
        assert_eq!(page.per_color_masks.len(), 2);
    }

    #[test]
    fn test_parse_dimension_units_and_auto_scale() {
        let texts = vec![
            "147 cm".to_string(),
            "48 cm".to_string(),
            "900 cm".to_string(),
            "2.5 m".to_string(),
            "770 mm".to_string(),
        ];
        let parsed = parse_dimension_labels_cm(&texts);
        assert!(parsed.iter().any(|(v, _)| (*v - 900.0).abs() < 0.01));
        assert!(parsed.iter().any(|(v, _)| (*v - 250.0).abs() < 0.01));
        assert!(parsed.iter().any(|(v, _)| (*v - 77.0).abs() < 0.01));

        // 模拟 PIZZA NAPOLI：标注 900 cm，而 PDF 中最长红线为 90 cm => 自动识别 1:10 (10.0x)
        let (ratio, note) = infer_auto_scale_from_dimensions(
            &["900 cm".to_string(), "48 cm".to_string()],
            &[900.0],
            0.1, // 900 px * 0.1 = 90 cm
        );
        assert!((ratio - 10.0).abs() < 1e-6);
        assert!(note.unwrap().contains("1:10"));
    }
}
