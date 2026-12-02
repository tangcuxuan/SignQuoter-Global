use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};

use dxf::entities::EntityType;
use dxf::enums::Units;
use dxf::Drawing;

use crate::pdf_loader::{self, PdfColorAlphaMask};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Empty,
    Image,
    Pdf,
    Dxf,
    Svg,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Rect2D {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Rect2D {
    pub fn empty() -> Self {
        Self {
            min_x: f64::INFINITY,
            min_y: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            max_y: f64::NEG_INFINITY,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x >= self.min_x
            && self.max_y >= self.min_y
    }

    pub fn width(&self) -> f64 {
        if self.is_valid() {
            (self.max_x - self.min_x).max(0.0)
        } else {
            0.0
        }
    }

    pub fn height(&self) -> f64 {
        if self.is_valid() {
            (self.max_y - self.min_y).max(0.0)
        } else {
            0.0
        }
    }

    pub fn include_point(&mut self, x: f64, y: f64) {
        if x < self.min_x {
            self.min_x = x;
        }
        if y < self.min_y {
            self.min_y = y;
        }
        if x > self.max_x {
            self.max_x = x;
        }
        if y > self.max_y {
            self.max_y = y;
        }
    }

    pub fn union(&self, other: &Rect2D) -> Rect2D {
        if !self.is_valid() {
            return *other;
        }
        if !other.is_valid() {
            return *self;
        }
        Rect2D {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    pub fn intersects_expanded(&self, other: &Rect2D, margin: f64) -> bool {
        self.min_x - margin <= other.max_x
            && self.max_x + margin >= other.min_x
            && self.min_y - margin <= other.max_y
            && self.max_y + margin >= other.min_y
    }
}

#[derive(Debug, Clone)]
pub struct VectorPolyline {
    pub points: Vec<[f64; 2]>,
}

impl VectorPolyline {
    pub fn bounds(&self) -> Rect2D {
        let mut r = Rect2D::empty();
        for p in &self.points {
            r.include_point(p[0], p[1]);
        }
        r
    }

    pub fn length(&self) -> f64 {
        let mut len = 0.0;
        for w in self.points.windows(2) {
            let dx = w[1][0] - w[0][0];
            let dy = w[1][1] - w[0][1];
            len += (dx * dx + dy * dy).sqrt();
        }
        len
    }
}

#[derive(Debug, Clone)]
pub struct DetectedBox {
    pub label: String,
    pub enabled: bool,
    pub rect: Rect2D,
    /// 文档坐标系下的路径长度 (DXF/SVG/PDF矢量为精确长度，图片为估算中心线长度)
    pub raw_path_len: f64,
    pub quantity: usize,
    /// 该字块的主色 RGB
    pub color: [u8; 3],
    /// 所属颜色图层索引
    pub color_layer: usize,
    /// 可选：为单个字块单独指定款式索引（例如同图大字正发光 + 底排小字金属字）
    pub product_override: Option<usize>,
    /// 若用户手动修改尺寸，覆盖自动换算结果 (width_cm, height_cm, path_m)
    pub manual_override: Option<(f64, f64, f64)>,
}

#[derive(Debug, Clone)]
pub struct ColorLayer {
    pub rgb: [u8; 3],
    pub enabled: bool,
    pub count: usize,
}

impl DetectedBox {
    pub fn width_cm(&self, cm_per_unit: f64) -> f64 {
        if let Some((w, _, _)) = self.manual_override {
            w
        } else {
            self.rect.width() * cm_per_unit
        }
    }

    pub fn height_cm(&self, cm_per_unit: f64) -> f64 {
        if let Some((_, h, _)) = self.manual_override {
            h
        } else {
            self.rect.height() * cm_per_unit
        }
    }

    pub fn path_length_m(&self, cm_per_unit: f64) -> f64 {
        if let Some((_, _, p)) = self.manual_override {
            p
        } else {
            (self.raw_path_len * cm_per_unit) / 100.0
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageDetectConfig {
    pub threshold: u8,
    pub invert: bool,
    pub merge_gap_px: f64,
    pub min_size_px: f64,
    /// 自动过滤红色尺寸标注与标注线（CAD/AI/CDR 图纸常见）
    pub filter_red_annotations: bool,
    /// 自动过滤极细辅助线/边框线
    pub filter_thin_lines: bool,
    /// 最小有效字块尺寸 (cm)，用于过滤掉 1cm 左右的标注小字 (如 mm)
    pub min_size_cm: f64,
    /// 可选：只识别指定颜色（吸管点选字母颜色）
    pub target_color: Option<[u8; 3]>,
    pub color_tolerance: u8,
    /// false(默认)=按颜色分开连通（同色连成一块，异色拼接自动分开）；true=异色相连也合并（喷漆/UV一体）
    pub merge_adjacent_colors: bool,
}

impl Default for ImageDetectConfig {
    fn default() -> Self {
        Self {
            threshold: 35,
            invert: false,
            merge_gap_px: 0.0,
            min_size_px: 8.0,
            filter_red_annotations: true,
            filter_thin_lines: true,
            min_size_cm: 1.0,
            target_color: None,
            color_tolerance: 55,
            merge_adjacent_colors: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnalyzedDocument {
    pub kind: DocKind,
    pub name: String,
    pub source_path: Option<PathBuf>,
    pub pdf_page_index: u32,
    pub pdf_page_count: u32,
    pub pdf_used_vectors: bool,
    pub auto_scale_note: Option<String>,
    pub pdf_clean_mask_rgba: Option<(usize, usize, Vec<u8>)>,
    pub pdf_per_color_masks: Vec<PdfColorAlphaMask>,
    pub canvas_bounds: Rect2D,
    pub content_bounds: Rect2D,
    pub polylines: Vec<VectorPolyline>,
    pub image_rgba: Option<(usize, usize, Vec<u8>)>,
    /// 原始 1:1 基准比例 (1 文档单位 = 多少 cm)，用于 1:1 / 1:2 / 1:5 / 1:10 快捷切换
    pub base_cm_per_unit: f64,
    /// 当前生效比例 (1 文档单位 = 多少 cm)
    pub cm_per_unit: f64,
    /// 颜色图层列表（点击即可一键开关某颜色的所有字块）
    pub color_layers: Vec<ColorLayer>,
    /// 可选：限定识别区域 (ROI)，设置后仅框内字块参与报价
    pub roi: Option<Rect2D>,
    pub boxes: Vec<DetectedBox>,
}

impl AnalyzedDocument {
    pub fn empty() -> Self {
        Self {
            kind: DocKind::Empty,
            name: String::new(),
            source_path: None,
            pdf_page_index: 0,
            pdf_page_count: 0,
            pdf_used_vectors: false,
            auto_scale_note: None,
            pdf_clean_mask_rgba: None,
            pdf_per_color_masks: Vec::new(),
            canvas_bounds: Rect2D {
                min_x: 0.0,
                min_y: 0.0,
                max_x: 100.0,
                max_y: 100.0,
            },
            content_bounds: Rect2D::empty(),
            polylines: Vec::new(),
            image_rgba: None,
            base_cm_per_unit: 0.1,
            cm_per_unit: 0.1,
            color_layers: Vec::new(),
            roi: None,
            boxes: Vec::new(),
        }
    }

    pub fn total_content_width_cm(&self) -> f64 {
        self.content_bounds.width() * self.cm_per_unit
    }

    pub fn total_content_height_cm(&self) -> f64 {
        self.content_bounds.height() * self.cm_per_unit
    }

    pub fn set_total_width_cm(&mut self, target_cm: f64) {
        let w = self.content_bounds.width();
        if w > 1e-6 && target_cm > 0.0 {
            self.cm_per_unit = target_cm / w;
        }
    }

    pub fn set_total_height_cm(&mut self, target_cm: f64) {
        let h = self.content_bounds.height();
        if h > 1e-6 && target_cm > 0.0 {
            self.cm_per_unit = target_cm / h;
        }
    }

    pub fn re_detect_image(&mut self, cfg: &ImageDetectConfig) {
        if self.kind == DocKind::Pdf
            && !cfg.merge_adjacent_colors
            && cfg.target_color.is_none()
            && !self.pdf_per_color_masks.is_empty()
        {
            if let Some((w, h, _)) = self.image_rgba.as_ref() {
                let (mut boxes, content_bounds) = detect_boxes_from_per_color_masks(
                    *w,
                    *h,
                    &self.pdf_per_color_masks,
                    cfg,
                    self.cm_per_unit,
                );
                self.color_layers = build_color_layers(&mut boxes, cfg.filter_red_annotations);
                self.boxes = boxes;
                if content_bounds.is_valid() {
                    self.content_bounds = content_bounds;
                }
                self.apply_layer_and_roi_filters();
                return;
            }
        }
        let src = if self.kind == DocKind::Pdf {
            self.pdf_clean_mask_rgba.as_ref().or(self.image_rgba.as_ref())
        } else {
            self.image_rgba.as_ref()
        };
        if let Some((w, h, rgba)) = src {
            let (mut boxes, content_bounds) =
                detect_boxes_from_rgba(*w, *h, rgba, cfg, Some(self.cm_per_unit));
            self.color_layers = build_color_layers(&mut boxes, cfg.filter_red_annotations);
            self.boxes = boxes;
            if content_bounds.is_valid() {
                self.content_bounds = content_bounds;
            }
            self.apply_layer_and_roi_filters();
        }
    }

    /// 根据颜色图层开关和 ROI 识别区，同步每个字块的启用状态
    pub fn apply_layer_and_roi_filters(&mut self) {
        for b in &mut self.boxes {
            let layer_ok = self
                .color_layers
                .get(b.color_layer)
                .map(|l| l.enabled)
                .unwrap_or(true);
            let roi_ok = if let Some(r) = self.roi {
                let cx = (b.rect.min_x + b.rect.max_x) * 0.5;
                let cy = (b.rect.min_y + b.rect.max_y) * 0.5;
                cx >= r.min_x && cx <= r.max_x && cy >= r.min_y && cy <= r.max_y
            } else {
                true
            };
            b.enabled = layer_ok && roi_ok;
        }
    }

    pub fn sample_image_rgb(&self, doc_x: f64, doc_y: f64) -> Option<[u8; 3]> {
        let (w, h, rgba) = self.image_rgba.as_ref()?;
        let x = doc_x.round() as isize;
        let y = doc_y.round() as isize;
        if x < 0 || y < 0 || (x as usize) >= *w || (y as usize) >= *h {
            return None;
        }
        let idx = ((y as usize) * (*w) + (x as usize)) * 4;
        Some([rgba[idx], rgba[idx + 1], rgba[idx + 2]])
    }

    pub fn re_cluster_vectors(&mut self, merge_gap_units: f64) {
        if !self.polylines.is_empty() {
            self.boxes = cluster_polylines(&self.polylines, merge_gap_units);
        }
    }
}

/// 根据文件扩展名自动导入 PDF / DXF / SVG / 图片
pub fn load_file(path: &Path, img_cfg: &ImageDetectConfig) -> Result<AnalyzedDocument, String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string();

    match ext.as_str() {
        "pdf" | "ai" => load_pdf_page(path, 0, img_cfg),
        "dxf" => load_dxf(path, name),
        "svg" => load_svg(path, name),
        "png" | "jpg" | "jpeg" | "bmp" | "webp" => {
            let img = image::open(path).map_err(|e| format!("Failed to open image: {}", e))?;
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let mut doc =
                analyze_image_rgba(name, w as usize, h as usize, rgba.into_raw(), img_cfg);
            doc.source_path = Some(path.to_path_buf());
            Ok(doc)
        }
        _ => Err(format!(
            "Unsupported file format: .{} (Supported: PDF / AI / DXF / SVG / PNG / JPG / BMP / WebP)",
            ext
        )),
    }
}

/// 加载并分析 PDF 指定页（优先使用「矢量提纯掩膜 + 物理连通合并」：
/// 相连的双色拼接图形自动合成 1 个整体，有空隙的自动分开，描边标注线与文本 100% 剔除）
pub fn load_pdf_page(
    path: &Path,
    page_index: u32,
    cfg: &ImageDetectConfig,
) -> Result<AnalyzedDocument, String> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled.pdf")
        .to_string();
    let rendered = pdf_loader::render_pdf_page(path, page_index)?;
    let cm_per_unit = rendered.page_width_cm / (rendered.width.max(1) as f64);

    let pdf_used_vectors = !rendered.per_color_masks.is_empty() || rendered.clean_vector_rgba.is_some();
    let (mut boxes, content_bounds) =
        if !cfg.merge_adjacent_colors && cfg.target_color.is_none() && !rendered.per_color_masks.is_empty() {
            detect_boxes_from_per_color_masks(
                rendered.width,
                rendered.height,
                &rendered.per_color_masks,
                cfg,
                cm_per_unit,
            )
        } else {
            let detect_rgba = rendered
                .clean_vector_rgba
                .as_deref()
                .unwrap_or(&rendered.rgba);
            detect_boxes_from_rgba(
                rendered.width,
                rendered.height,
                detect_rgba,
                cfg,
                Some(cm_per_unit),
            )
        };

    let color_layers = build_color_layers(&mut boxes, cfg.filter_red_annotations);

    let canvas_bounds = Rect2D {
        min_x: 0.0,
        min_y: 0.0,
        max_x: rendered.width as f64,
        max_y: rendered.height as f64,
    };
    let effective_content = if content_bounds.is_valid() {
        content_bounds
    } else {
        canvas_bounds
    };

    let pdf_clean_mask_rgba = rendered
        .clean_vector_rgba
        .map(|m| (rendered.width, rendered.height, m));

    let mut doc = AnalyzedDocument {
        kind: DocKind::Pdf,
        name,
        source_path: Some(path.to_path_buf()),
        pdf_page_index: page_index.min(rendered.page_count.saturating_sub(1)),
        pdf_page_count: rendered.page_count,
        pdf_used_vectors,
        auto_scale_note: rendered.auto_scale_note,
        pdf_clean_mask_rgba,
        pdf_per_color_masks: rendered.per_color_masks,
        canvas_bounds,
        content_bounds: effective_content,
        polylines: Vec::new(),
        image_rgba: Some((rendered.width, rendered.height, rendered.rgba)),
        base_cm_per_unit: cm_per_unit,
        cm_per_unit,
        color_layers,
        roi: None,
        boxes,
    };
    doc.apply_layer_and_roi_filters();
    Ok(doc)
}

/// 从 RGBA 像素数据构造并自动识别字块
pub fn analyze_image_rgba(
    name: String,
    w: usize,
    h: usize,
    rgba: Vec<u8>,
    cfg: &ImageDetectConfig,
) -> AnalyzedDocument {
    let (mut boxes, content_bounds) = detect_boxes_from_rgba(w, h, &rgba, cfg, None);
    let color_layers = build_color_layers(&mut boxes, cfg.filter_red_annotations);
    let canvas_bounds = Rect2D {
        min_x: 0.0,
        min_y: 0.0,
        max_x: w as f64,
        max_y: h as f64,
    };
    let effective_content = if content_bounds.is_valid() {
        content_bounds
    } else {
        canvas_bounds
    };
    // 默认按整体总宽 100cm 初始化比例尺，用户可一键修改总宽/总高或两点标尺校准
    let cm_per_unit = if effective_content.width() > 1e-3 {
        100.0 / effective_content.width()
    } else {
        0.1
    };

    let mut doc = AnalyzedDocument {
        kind: DocKind::Image,
        name,
        source_path: None,
        pdf_page_index: 0,
        pdf_page_count: 0,
        pdf_used_vectors: false,
        auto_scale_note: None,
        pdf_clean_mask_rgba: None,
        pdf_per_color_masks: Vec::new(),
        canvas_bounds,
        content_bounds: effective_content,
        polylines: Vec::new(),
        image_rgba: Some((w, h, rgba)),
        base_cm_per_unit: cm_per_unit,
        cm_per_unit,
        color_layers,
        roi: None,
        boxes,
    };
    doc.apply_layer_and_roi_filters();
    doc
}

/// 将检测到的字块按主色聚成颜色图层（相似色自动归类；若开启过滤红字标注则红色图层默认取消勾选）
fn build_color_layers(boxes: &mut [DetectedBox], default_uncheck_red: bool) -> Vec<ColorLayer> {
    let mut layers: Vec<(i64, i64, i64, usize)> = Vec::new(); // (sum_r, sum_g, sum_b, count)
    let tol_sq: i32 = 55 * 55 * 3;

    for b in boxes.iter_mut() {
        let [r, g, bl] = b.color;
        let mut found = None;
        for (li, &(sr, sg, sb, cnt)) in layers.iter().enumerate() {
            let ar = (sr / cnt as i64) as i32;
            let ag = (sg / cnt as i64) as i32;
            let ab = (sb / cnt as i64) as i32;
            let dr = r as i32 - ar;
            let dg = g as i32 - ag;
            let db = bl as i32 - ab;
            if dr * dr + dg * dg + db * db <= tol_sq {
                found = Some(li);
                break;
            }
        }
        let idx = if let Some(li) = found {
            layers[li].0 += r as i64;
            layers[li].1 += g as i64;
            layers[li].2 += bl as i64;
            layers[li].3 += 1;
            li
        } else {
            layers.push((r as i64, g as i64, bl as i64, 1));
            layers.len() - 1
        };
        b.color_layer = idx;
    }

    layers
        .into_iter()
        .map(|(sr, sg, sb, cnt)| {
            let rgb = [
                (sr / cnt as i64).clamp(0, 255) as u8,
                (sg / cnt as i64).clamp(0, 255) as u8,
                (sb / cnt as i64).clamp(0, 255) as u8,
            ];
            let enabled = !(default_uncheck_red && is_red_annotation(rgb[0], rgb[1], rgb[2]));
            ColorLayer {
                rgb,
                enabled,
                count: cnt,
            }
        })
        .collect()
}

/// 按颜色分层的纯净矢量掩膜提取字块：
/// 1) 全分辨率跑 BFS 连通域（取消 900px 二次降采样，边缘阈值放宽到 alpha>=32），同色相连合为 1 块，异色 100% 分开；
/// 2) 用 PDF 原始 64 位浮点矢量路径包围盒回填最终尺寸，彻底消除像素取整误差（15mm 精准显示为 1.5cm）。
fn detect_boxes_from_per_color_masks(
    w: usize,
    h: usize,
    masks: &[PdfColorAlphaMask],
    cfg: &ImageDetectConfig,
    cm_per_unit: f64,
) -> (Vec<DetectedBox>, Rect2D) {
    if w == 0 || h == 0 || masks.is_empty() {
        return (Vec::new(), Rect2D::empty());
    }

    let mut raw_comps: Vec<(Rect2D, f64, [u8; 3])> = Vec::new();
    let mut comp_ids = vec![0u32; w * h];
    let mut queue = Vec::new();

    for layer in masks {
        if layer.alpha.len() < w * h {
            continue;
        }
        comp_ids.fill(0);
        let alpha = &layer.alpha;

        let mut layer_comps: Vec<(Rect2D, f64)> = Vec::new();
        let mut next_id: u32 = 1;

        for y in 0..h {
            let row_off = y * w;
            for x in 0..w {
                let start = row_off + x;
                if comp_ids[start] != 0 || alpha[start] < 32 {
                    continue;
                }
                let cid = next_id;
                next_id += 1;
                comp_ids[start] = cid;
                queue.clear();
                queue.push((x, y));
                let mut head = 0;

                let mut min_x = x;
                let mut max_x = x;
                let mut min_y = y;
                let mut max_y = y;
                let mut boundary_px = 0usize;

                while head < queue.len() {
                    let (cx, cy) = queue[head];
                    head += 1;
                    if cx < min_x { min_x = cx; }
                    if cx > max_x { max_x = cx; }
                    if cy < min_y { min_y = cy; }
                    if cy > max_y { max_y = cy; }

                    let mut is_boundary = false;
                    if cx > 0 {
                        let nidx = cy * w + (cx - 1);
                        if alpha[nidx] < 32 {
                            is_boundary = true;
                        } else if comp_ids[nidx] == 0 {
                            comp_ids[nidx] = cid;
                            queue.push((cx - 1, cy));
                        }
                    } else {
                        is_boundary = true;
                    }
                    if cx + 1 < w {
                        let nidx = cy * w + (cx + 1);
                        if alpha[nidx] < 32 {
                            is_boundary = true;
                        } else if comp_ids[nidx] == 0 {
                            comp_ids[nidx] = cid;
                            queue.push((cx + 1, cy));
                        }
                    } else {
                        is_boundary = true;
                    }
                    if cy > 0 {
                        let nidx = (cy - 1) * w + cx;
                        if alpha[nidx] < 32 {
                            is_boundary = true;
                        } else if comp_ids[nidx] == 0 {
                            comp_ids[nidx] = cid;
                            queue.push((cx, cy - 1));
                        }
                    } else {
                        is_boundary = true;
                    }
                    if cy + 1 < h {
                        let nidx = (cy + 1) * w + cx;
                        if alpha[nidx] < 32 {
                            is_boundary = true;
                        } else if comp_ids[nidx] == 0 {
                            comp_ids[nidx] = cid;
                            queue.push((cx, cy + 1));
                        }
                    } else {
                        is_boundary = true;
                    }

                    if is_boundary {
                        boundary_px += 1;
                    }
                }

                let pix_rect = Rect2D {
                    min_x: min_x as f64,
                    min_y: min_y as f64,
                    max_x: (max_x + 1) as f64,
                    max_y: (max_y + 1) as f64,
                };
                layer_comps.push((pix_rect, (boundary_px as f64) * 0.45));
            }
        }

        // 用该颜色层的原始 64 位浮点矢量包围盒回填精确尺寸，彻底消除像素取整与抗锯齿缩水
        let mut exact_bounds: Vec<Rect2D> = vec![Rect2D::empty(); layer_comps.len()];
        for op_r in &layer.exact_op_rects {
            let x0 = (op_r.min_x.floor() as isize).clamp(0, (w as isize) - 1) as usize;
            let y0 = (op_r.min_y.floor() as isize).clamp(0, (h as isize) - 1) as usize;
            let x1 = (op_r.max_x.ceil() as isize).clamp(0, (w as isize) - 1) as usize;
            let y1 = (op_r.max_y.ceil() as isize).clamp(0, (h as isize) - 1) as usize;
            // 在该矢量路径包围盒内快速采样，找到它所属的连通分量 ID
            let step_x = ((x1 - x0) / 8).max(1);
            let step_y = ((y1 - y0) / 8).max(1);
            let mut matched_cid = 0u32;
            'find_cid: for sy in (y0..=y1).step_by(step_y) {
                for sx in (x0..=x1).step_by(step_x) {
                    let c = comp_ids[sy * w + sx];
                    if c != 0 {
                        matched_cid = c;
                        break 'find_cid;
                    }
                }
            }
            if matched_cid > 0 {
                let idx = (matched_cid - 1) as usize;
                let r = Rect2D {
                    min_x: op_r.min_x,
                    min_y: op_r.min_y,
                    max_x: op_r.max_x,
                    max_y: op_r.max_y,
                };
                exact_bounds[idx] = exact_bounds[idx].union(&r);
            }
        }

        for (idx, (pix_rect, est_path)) in layer_comps.into_iter().enumerate() {
            let eb = exact_bounds[idx];
            // 安全校验：只有与像素连通框各边偏差均在 ±3px 以内的精确矢量框才采用，
            // 彻底杜绝复合路径把单个字母撑成整行宽！
            let close_enough = eb.is_valid()
                && (eb.min_x - pix_rect.min_x).abs() <= 3.0
                && (eb.min_y - pix_rect.min_y).abs() <= 3.0
                && (eb.max_x - pix_rect.max_x).abs() <= 3.0
                && (eb.max_y - pix_rect.max_y).abs() <= 3.0;
            let final_rect = if close_enough { eb } else { pix_rect };
            let covers_all =
                final_rect.width() > w as f64 * 0.96 && final_rect.height() > h as f64 * 0.96;
            if !covers_all {
                raw_comps.push((final_rect, est_path, layer.color));
            }
        }
    }

    let merged = if cfg.merge_gap_px > 0.01 {
        merge_colored_single_pass(&raw_comps, cfg.merge_gap_px)
    } else {
        raw_comps
    };

    let mut content_bounds = Rect2D::empty();
    let mut filtered: Vec<(Rect2D, f64, [u8; 3])> = merged
        .into_iter()
        .filter(|(r, _, _)| {
            let pass_px = r.width() >= cfg.min_size_px || r.height() >= cfg.min_size_px;
            let max_cm = r.width().max(r.height()) * cm_per_unit;
            pass_px && max_cm >= cfg.min_size_cm
        })
        .collect();

    sort_reading_order_colored(&mut filtered);

    let mut boxes = Vec::with_capacity(filtered.len());
    for (idx, (rect, path_len, color)) in filtered.into_iter().enumerate() {
        content_bounds = content_bounds.union(&rect);
        boxes.push(DetectedBox {
            label: format!("Item #{}", idx + 1),
            enabled: true,
            rect,
            raw_path_len: path_len,
            quantity: 1,
            color,
            color_layer: 0,
            product_override: None,
            manual_override: None,
        });
    }
    (boxes, content_bounds)
}

fn is_red_annotation(r: u8, g: u8, b: u8) -> bool {
    let rf = r as i32;
    let gf = g as i32;
    let bf = b as i32;
    // True red / magenta CAD dimension callouts — excludes warm orange/amber/gold signs
    rf > 130 && (rf - gf) > 55 && (rf - bf) > 45 && (gf - bf) < 40
}

fn detect_boxes_from_rgba(
    w: usize,
    h: usize,
    rgba: &[u8],
    cfg: &ImageDetectConfig,
    cm_per_unit: Option<f64>,
) -> (Vec<DetectedBox>, Rect2D) {
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return (Vec::new(), Rect2D::empty());
    }

    // 降采样到最大 900px 以便极速识别 (<15ms)
    let max_dim = w.max(h) as f64;
    let scale = if max_dim > 900.0 { 900.0 / max_dim } else { 1.0 };
    let sw = ((w as f64 * scale).round() as usize).max(1);
    let sh = ((h as f64 * scale).round() as usize).max(1);

    let mut transparent_border = 0usize;
    let mut border_samples = 0usize;
    let mut bg_luma_sum = 0.0f64;

    let sample_rgba = |x: usize, y: usize| -> (u8, u8, u8, u8, f64) {
        let idx = (y * w + x) * 4;
        let r = rgba[idx];
        let g = rgba[idx + 1];
        let b = rgba[idx + 2];
        let a = rgba[idx + 3];
        let luma = 0.299 * (r as f64) + 0.587 * (g as f64) + 0.114 * (b as f64);
        (r, g, b, a, luma)
    };

    for x in (0..w).step_by((w / 40).max(1)) {
        for &y in &[0, h - 1] {
            let (_, _, _, a, l) = sample_rgba(x, y);
            if a < 128 {
                transparent_border += 1;
            }
            bg_luma_sum += l;
            border_samples += 1;
        }
    }
    for y in (0..h).step_by((h / 40).max(1)) {
        for &x in &[0, w - 1] {
            let (_, _, _, a, l) = sample_rgba(x, y);
            if a < 128 {
                transparent_border += 1;
            }
            bg_luma_sum += l;
            border_samples += 1;
        }
    }

    let use_alpha =
        border_samples > 0 && (transparent_border as f64 / border_samples as f64) > 0.5;
    let bg_luma = if border_samples > 0 {
        bg_luma_sum / border_samples as f64
    } else {
        255.0
    };
    let thresh = cfg.threshold as f64;
    let color_tol_sq = (cfg.color_tolerance as i32) * (cfg.color_tolerance as i32);

    let mut mask = vec![false; sw * sh];
    for sy in 0..sh {
        let oy = ((sy as f64 / scale) as usize).min(h - 1);
        for sx in 0..sw {
            let ox = ((sx as f64 / scale) as usize).min(w - 1);
            let (r, g, b, a, l) = sample_rgba(ox, oy);

            let fg = if let Some([tr, tg, tb]) = cfg.target_color {
                // 吸色过滤模式：只匹配与目标颜色接近的像素
                let dr = r as i32 - tr as i32;
                let dg = g as i32 - tg as i32;
                let db = b as i32 - tb as i32;
                a >= 80 && (dr * dr + dg * dg + db * db) <= color_tol_sq * 3
            } else {
                if cfg.filter_red_annotations && a >= 80 && is_red_annotation(r, g, b) {
                    false
                } else {
                    let raw_fg = if use_alpha {
                        a >= 80
                    } else {
                        (l - bg_luma).abs() > thresh
                    };
                    if cfg.invert { !raw_fg } else { raw_fg }
                }
            };
            mask[sy * sw + sx] = fg;
        }
    }

    // 预处理：在连通域提取前先剥离贯穿画面的极细水平/垂直参考线（防止参考线穿过字块导致粘连）
    if cfg.filter_thin_lines && sw >= 20 && sh >= 20 {
        let min_h_run = ((sw as f64) * 0.18).max(40.0) as usize;
        let min_v_run = ((sh as f64) * 0.18).max(40.0) as usize;
        let mut to_clear = vec![false; sw * sh];

        // 水平细线检测：某像素所在列的连续垂直厚度 <= 3px，且水平连续长度 >= min_h_run
        for sy in 0..sh {
            let mut run_start = 0usize;
            let mut in_run = false;
            for sx in 0..=sw {
                let is_thin_h = if sx < sw && mask[sy * sw + sx] {
                    let mut up = 0usize;
                    while sy >= up + 1 && up < 4 && mask[(sy - up - 1) * sw + sx] {
                        up += 1;
                    }
                    let mut down = 0usize;
                    while sy + down + 1 < sh && down < 4 && mask[(sy + down + 1) * sw + sx] {
                        down += 1;
                    }
                    (up + 1 + down) <= 3
                } else {
                    false
                };

                if is_thin_h {
                    if !in_run {
                        run_start = sx;
                        in_run = true;
                    }
                } else if in_run {
                    if sx - run_start >= min_h_run {
                        for cx in run_start..sx {
                            to_clear[sy * sw + cx] = true;
                        }
                    }
                    in_run = false;
                }
            }
        }

        // 垂直细线检测：某像素所在行的连续水平厚度 <= 3px，且垂直连续长度 >= min_v_run
        for sx in 0..sw {
            let mut run_start = 0usize;
            let mut in_run = false;
            for sy in 0..=sh {
                let is_thin_v = if sy < sh && mask[sy * sw + sx] {
                    let mut left = 0usize;
                    while sx >= left + 1 && left < 4 && mask[sy * sw + (sx - left - 1)] {
                        left += 1;
                    }
                    let mut right = 0usize;
                    while sx + right + 1 < sw && right < 4 && mask[sy * sw + (sx + right + 1)] {
                        right += 1;
                    }
                    (left + 1 + right) <= 3
                } else {
                    false
                };

                if is_thin_v {
                    if !in_run {
                        run_start = sy;
                        in_run = true;
                    }
                } else if in_run {
                    if sy - run_start >= min_v_run {
                        for cy in run_start..sy {
                            to_clear[cy * sw + sx] = true;
                        }
                    }
                    in_run = false;
                }
            }
        }

        for i in 0..mask.len() {
            if to_clear[i] {
                mask[i] = false;
            }
        }
    }

    // 4-邻域 BFS 连通域提取（同时统计每个字块的平均 RGB 颜色，用于颜色图层一键开关）
    let mut visited = vec![false; sw * sh];
    let mut raw_comps: Vec<(Rect2D, f64, [u8; 3])> = Vec::new();
    let mut queue = Vec::new();

    for sy in 0..sh {
        for sx in 0..sw {
            let start = sy * sw + sx;
            if !mask[start] || visited[start] {
                continue;
            }
            visited[start] = true;
            queue.clear();
            queue.push((sx, sy));
            let mut head = 0;

            let mut min_x = sx;
            let mut max_x = sx;
            let mut min_y = sy;
            let mut max_y = sy;
            let mut boundary_px = 0usize;
            let mut pixel_count = 0usize;
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;

            let ox0 = ((sx as f64 / scale) as usize).min(w - 1);
            let oy0 = ((sy as f64 / scale) as usize).min(h - 1);
            let (mut seed_r, mut seed_g, mut seed_b, _, mut seed_luma) = sample_rgba(ox0, oy0);
            // Avoid seeding from a faint anti-aliased edge pixel on curved letters (e.g. top of 'S'):
            // if a nearby foreground pixel has stronger contrast against the background, use it as seed.
            let mut best_contrast = (seed_luma - bg_luma).abs();
            for dy in 0..=2usize {
                let py = sy + dy;
                if py >= sh {
                    continue;
                }
                for dx in -1isize..=1isize {
                    let px_i = sx as isize + dx;
                    if px_i < 0 || px_i >= sw as isize {
                        continue;
                    }
                    let px = px_i as usize;
                    if mask[py * sw + px] && !visited[py * sw + px] {
                        let pox = ((px as f64 / scale) as usize).min(w - 1);
                        let poy = ((py as f64 / scale) as usize).min(h - 1);
                        let (pr, pg, pb, _, pl) = sample_rgba(pox, poy);
                        let c = (pl - bg_luma).abs();
                        if c > best_contrast {
                            best_contrast = c;
                            seed_r = pr;
                            seed_g = pg;
                            seed_b = pb;
                            seed_luma = pl;
                        }
                    }
                }
            }
            let _ = seed_luma;
            let color_split_tol_sq: i32 = 55 * 55 * 3;

            while head < queue.len() {
                let (cx, cy) = queue[head];
                head += 1;
                pixel_count += 1;
                if cx < min_x { min_x = cx; }
                if cx > max_x { max_x = cx; }
                if cy < min_y { min_y = cy; }
                if cy > max_y { max_y = cy; }

                let ox = ((cx as f64 / scale) as usize).min(w - 1);
                let oy = ((cy as f64 / scale) as usize).min(h - 1);
                let (pr, pg, pb, _, _) = sample_rgba(ox, oy);
                sum_r += pr as u64;
                sum_g += pg as u64;
                sum_b += pb as u64;

                let mut is_boundary = false;
                let neighbors = [
                    (cx.wrapping_sub(1), cy, cx > 0),
                    (cx + 1, cy, cx + 1 < sw),
                    (cx, cy.wrapping_sub(1), cy > 0),
                    (cx, cy + 1, cy + 1 < sh),
                ];
                for &(nx, ny, ok) in &neighbors {
                    if !ok {
                        is_boundary = true;
                        continue;
                    }
                    let nidx = ny * sw + nx;
                    if !mask[nidx] {
                        is_boundary = true;
                    } else if !visited[nidx] {
                        // 默认按颜色分开连通（同色连成一块，异色拼接自动断开）
                        let same_color = if cfg.merge_adjacent_colors {
                            true
                        } else {
                            let nox = ((nx as f64 / scale) as usize).min(w - 1);
                            let noy = ((ny as f64 / scale) as usize).min(h - 1);
                            let (nr, ng, nb, _, _) = sample_rgba(nox, noy);
                            let dr = nr as i32 - seed_r as i32;
                            let dg = ng as i32 - seed_g as i32;
                            let db = nb as i32 - seed_b as i32;
                            dr * dr + dg * dg + db * db <= color_split_tol_sq
                        };
                        if same_color {
                            visited[nidx] = true;
                            queue.push((nx, ny));
                        } else {
                            is_boundary = true;
                        }
                    }
                }
                if is_boundary {
                    boundary_px += 1;
                }
            }

            let comp_w = (max_x - min_x + 1) as f64;
            let comp_h = (max_y - min_y + 1) as f64;

            // Drop 1-2px anti-aliasing edge slivers that detach from curved letters
            if comp_w.min(comp_h) <= 2.5 && pixel_count <= 45 {
                continue;
            }

            // 过滤极细辅助线/参考线/表格边框线
            if cfg.filter_thin_lines {
                let min_side = comp_w.min(comp_h);
                let max_side = comp_w.max(comp_h);
                let aspect = max_side / min_side.max(1.0);
                let fill_ratio = pixel_count as f64 / (comp_w * comp_h).max(1.0);
                if (min_side <= 3.5 && max_side >= 15.0)
                    || (aspect > 14.0 && min_side <= 6.0)
                    || (fill_ratio < 0.03 && max_side > 100.0)
                {
                    continue;
                }
            }

            let rect = Rect2D {
                min_x: min_x as f64 / scale,
                min_y: min_y as f64 / scale,
                max_x: (max_x + 1) as f64 / scale,
                max_y: (max_y + 1) as f64 / scale,
            };
            // 忽略占满整张图的背景边框噪声
            let covers_all =
                rect.width() > w as f64 * 0.96 && rect.height() > h as f64 * 0.96;
            if !covers_all {
                let est_path = (boundary_px as f64 / scale) * 0.45;
                let cnt = pixel_count.max(1) as u64;
                let avg_color = [
                    (sum_r / cnt).min(255) as u8,
                    (sum_g / cnt).min(255) as u8,
                    (sum_b / cnt).min(255) as u8,
                ];
                raw_comps.push((rect, est_path, avg_color));
            }
        }
    }

    // 纯物理连通原则：
    // - 像素/矢量物理上连成一整块的（含双色无缝拼接）已在 BFS 中自然合并为 1 块；
    // - 中间有真实空隙、不能一体切割出来的（如 i 的点和竖干、小人圆头和下身、® 外圈和 R）默认严格保持分开；
    // - 仅当用户主动把「合并(px)」调大 (>0) 时，才按距离单轮合并。
    let merged = if cfg.merge_gap_px > 0.01 {
        merge_colored_single_pass(&raw_comps, cfg.merge_gap_px)
    } else {
        raw_comps
    };

    let mut content_bounds = Rect2D::empty();
    let mut filtered: Vec<(Rect2D, f64, [u8; 3])> = merged
        .into_iter()
        .filter(|(r, _, _)| {
            let pass_px = r.width() >= cfg.min_size_px || r.height() >= cfg.min_size_px;
            let pass_cm = if let Some(cu) = cm_per_unit {
                let max_cm = r.width().max(r.height()) * cu;
                max_cm >= cfg.min_size_cm
            } else {
                true
            };
            pass_px && pass_cm
        })
        .collect();

    sort_reading_order_colored(&mut filtered);

    let mut boxes = Vec::with_capacity(filtered.len());
    for (idx, (rect, path_len, color)) in filtered.into_iter().enumerate() {
        content_bounds = content_bounds.union(&rect);
        boxes.push(DetectedBox {
            label: format!("Item #{}", idx + 1),
            enabled: true,
            rect,
            raw_path_len: path_len,
            quantity: 1,
            color,
            color_layer: 0,
            product_override: None,
            manual_override: None,
        });
    }

    (boxes, content_bounds)
}

/// 解析 DXF CAD 图纸
fn load_dxf(path: &Path, name: String) -> Result<AnalyzedDocument, String> {
    let drawing = Drawing::load_file(path).map_err(|e| format!("Failed to parse DXF: {}", e))?;

    let cm_per_unit = match drawing.header.default_drawing_units {
        Units::Millimeters => 0.1,
        Units::Centimeters => 1.0,
        Units::Meters => 100.0,
        Units::Inches => 2.54,
        Units::Feet => 30.48,
        _ => 0.1, // 国内广告 CAD 图纸默认以 mm 为单位
    };

    // 索引 Block 以便解析 INSERT 引用
    let mut blocks: HashMap<String, &dxf::Block> = HashMap::new();
    for b in drawing.blocks() {
        blocks.insert(b.name.clone(), b);
    }

    let mut polylines = Vec::new();
    for entity in drawing.entities() {
        extract_dxf_entity(
            &entity.specific,
            &blocks,
            (0.0, 0.0, 1.0, 1.0, 0.0),
            &mut polylines,
            0,
        );
    }

    if polylines.is_empty() {
        return Err("No recognizable vector paths found in DXF (make sure text is converted to outlines/exploded)".to_string());
    }

    // DXF Y轴向上，翻转 Y 轴使其在屏幕上正向显示
    for pl in &mut polylines {
        for p in &mut pl.points {
            p[1] = -p[1];
        }
    }

    let mut bounds = Rect2D::empty();
    for pl in &polylines {
        bounds = bounds.union(&pl.bounds());
    }

    // 默认合并间距为整体高度的 0.5%（处理双线轮廓与轻微间隙）
    let default_gap = (bounds.height() * 0.005).max(0.5);
    let boxes = cluster_polylines(&polylines, default_gap);

    Ok(AnalyzedDocument {
        kind: DocKind::Dxf,
        name,
        source_path: Some(path.to_path_buf()),
        pdf_page_index: 0,
        pdf_page_count: 0,
        pdf_used_vectors: false,
        auto_scale_note: None,
        pdf_clean_mask_rgba: None,
        pdf_per_color_masks: Vec::new(),
        canvas_bounds: bounds,
        content_bounds: bounds,
        polylines,
        image_rgba: None,
        base_cm_per_unit: cm_per_unit,
        cm_per_unit,
        color_layers: Vec::new(),
        roi: None,
        boxes,
    })
}

fn transform_pt(x: f64, y: f64, tf: (f64, f64, f64, f64, f64)) -> [f64; 2] {
    let (tx, ty, sx, sy, rot_deg) = tf;
    let rad = rot_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let rx = x * sx;
    let ry = y * sy;
    [rx * c - ry * s + tx, rx * s + ry * c + ty]
}

fn extract_dxf_entity(
    specific: &EntityType,
    blocks: &HashMap<String, &dxf::Block>,
    tf: (f64, f64, f64, f64, f64),
    out: &mut Vec<VectorPolyline>,
    depth: usize,
) {
    if depth > 6 {
        return;
    }
    match specific {
        EntityType::Line(line) => {
            out.push(VectorPolyline {
                points: vec![
                    transform_pt(line.p1.x, line.p1.y, tf),
                    transform_pt(line.p2.x, line.p2.y, tf),
                ],
            });
        }
        EntityType::LwPolyline(lwp) => {
            let mut pts = Vec::new();
            let n = lwp.vertices.len();
            for i in 0..n {
                let v = &lwp.vertices[i];
                pts.push(transform_pt(v.x, v.y, tf));
                if v.bulge.abs() > 1e-6 && (i + 1 < n || lwp.is_closed()) {
                    let next = &lwp.vertices[(i + 1) % n];
                    append_bulge_arc(&mut pts, (v.x, v.y), (next.x, next.y), v.bulge, tf);
                }
            }
            if lwp.is_closed() && !pts.is_empty() {
                pts.push(pts[0]);
            }
            if pts.len() >= 2 {
                out.push(VectorPolyline { points: pts });
            }
        }
        EntityType::Polyline(pl) => {
            let mut pts: Vec<[f64; 2]> = pl
                .vertices()
                .map(|v| transform_pt(v.location.x, v.location.y, tf))
                .collect();
            if pl.is_closed() && !pts.is_empty() {
                pts.push(pts[0]);
            }
            if pts.len() >= 2 {
                out.push(VectorPolyline { points: pts });
            }
        }
        EntityType::Circle(c) => {
            let segs = 36;
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = (i as f64 / segs as f64) * 2.0 * PI;
                pts.push(transform_pt(
                    c.center.x + c.radius * a.cos(),
                    c.center.y + c.radius * a.sin(),
                    tf,
                ));
            }
            out.push(VectorPolyline { points: pts });
        }
        EntityType::Arc(arc) => {
            let start = arc.start_angle.to_radians();
            let mut end = arc.end_angle.to_radians();
            if end < start {
                end += 2.0 * PI;
            }
            let segs = (((end - start) / (PI / 16.0)).ceil() as usize).clamp(4, 48);
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let a = start + (end - start) * (i as f64 / segs as f64);
                pts.push(transform_pt(
                    arc.center.x + arc.radius * a.cos(),
                    arc.center.y + arc.radius * a.sin(),
                    tf,
                ));
            }
            out.push(VectorPolyline { points: pts });
        }
        EntityType::Ellipse(el) => {
            let major_x = el.major_axis.x;
            let major_y = el.major_axis.y;
            let minor_x = -major_y * el.minor_axis_ratio;
            let minor_y = major_x * el.minor_axis_ratio;
            let start = el.start_parameter;
            let mut end = el.end_parameter;
            if end <= start {
                end += 2.0 * PI;
            }
            let segs = 32;
            let mut pts = Vec::with_capacity(segs + 1);
            for i in 0..=segs {
                let t = start + (end - start) * (i as f64 / segs as f64);
                let x = el.center.x + major_x * t.cos() + minor_x * t.sin();
                let y = el.center.y + major_y * t.cos() + minor_y * t.sin();
                pts.push(transform_pt(x, y, tf));
            }
            out.push(VectorPolyline { points: pts });
        }
        EntityType::Spline(sp) => {
            let pts: Vec<[f64; 2]> = if !sp.fit_points.is_empty() {
                sp.fit_points
                    .iter()
                    .map(|p| transform_pt(p.x, p.y, tf))
                    .collect()
            } else {
                sp.control_points
                    .iter()
                    .map(|p| transform_pt(p.x, p.y, tf))
                    .collect()
            };
            if pts.len() >= 2 {
                out.push(VectorPolyline { points: pts });
            }
        }
        EntityType::Insert(ins) => {
            if let Some(block) = blocks.get(&ins.name) {
                let child_tf = (
                    tf.0 + ins.location.x * tf.2,
                    tf.1 + ins.location.y * tf.3,
                    tf.2 * ins.x_scale_factor,
                    tf.3 * ins.y_scale_factor,
                    tf.4 + ins.rotation,
                );
                for ent in &block.entities {
                    extract_dxf_entity(&ent.specific, blocks, child_tf, out, depth + 1);
                }
            }
        }
        _ => {}
    }
}

fn append_bulge_arc(
    pts: &mut Vec<[f64; 2]>,
    p1: (f64, f64),
    p2: (f64, f64),
    bulge: f64,
    tf: (f64, f64, f64, f64, f64),
) {
    let dx = p2.0 - p1.0;
    let dy = p2.1 - p1.1;
    let chord = (dx * dx + dy * dy).sqrt();
    if chord < 1e-6 {
        return;
    }
    let theta = 4.0 * bulge.atan();
    let sin_half = (theta / 2.0).sin();
    if sin_half.abs() < 1e-6 {
        return;
    }
    let r = (chord / (2.0 * sin_half)).abs();
    let mid_x = (p1.0 + p2.0) * 0.5;
    let mid_y = (p1.1 + p2.1) * 0.5;
    let dist_to_center = (r * r - (chord * 0.5).powi(2)).max(0.0).sqrt();
    let nx = -dy / chord;
    let ny = dx / chord;
    let sign = if bulge > 0.0 { 1.0 } else { -1.0 };
    let flip = if theta.abs() > PI { -1.0 } else { 1.0 };
    let cx = mid_x + nx * dist_to_center * sign * flip;
    let cy = mid_y + ny * dist_to_center * sign * flip;

    let start_a = (p1.1 - cy).atan2(p1.0 - cx);
    let segs = ((theta.abs() / (PI / 12.0)).ceil() as usize).clamp(3, 24);
    for i in 1..segs {
        let a = start_a + theta * (i as f64 / segs as f64);
        pts.push(transform_pt(cx + r * a.cos(), cy + r * a.sin(), tf));
    }
}

/// 解析 SVG 矢量图纸
fn load_svg(path: &Path, name: String) -> Result<AnalyzedDocument, String> {
    let data = std::fs::read(path).map_err(|e| format!("Failed to read SVG: {}", e))?;
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_data(&data, &opt).map_err(|e| format!("Failed to parse SVG: {}", e))?;

    let mut polylines = Vec::new();
    collect_svg_group(tree.root(), &mut polylines);

    if polylines.is_empty() {
        return Err("No vector paths detected in SVG (convert text to outlines in Illustrator/CorelDRAW first)".to_string());
    }

    let mut bounds = Rect2D::empty();
    for pl in &polylines {
        bounds = bounds.union(&pl.bounds());
    }

    let default_gap = (bounds.height() * 0.005).max(0.5);
    let boxes = cluster_polylines(&polylines, default_gap);

    let cm_per_unit = 2.54 / 96.0;
    Ok(AnalyzedDocument {
        kind: DocKind::Svg,
        name,
        source_path: Some(path.to_path_buf()),
        pdf_page_index: 0,
        pdf_page_count: 0,
        pdf_used_vectors: false,
        auto_scale_note: None,
        pdf_clean_mask_rgba: None,
        pdf_per_color_masks: Vec::new(),
        canvas_bounds: bounds,
        content_bounds: bounds,
        polylines,
        image_rgba: None,
        base_cm_per_unit: cm_per_unit,
        cm_per_unit,
        color_layers: Vec::new(),
        roi: None,
        boxes,
    })
}

fn collect_svg_group(group: &usvg::Group, out: &mut Vec<VectorPolyline>) {
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => collect_svg_group(g, out),
            usvg::Node::Path(p) => {
                let tf = p.abs_transform();
                let mut cur_pts: Vec<[f64; 2]> = Vec::new();
                let mut cur = [0.0f64, 0.0f64];
                let mut start = [0.0f64, 0.0f64];

                let apply = |x: f32, y: f32| -> [f64; 2] {
                    let mut pt = usvg::tiny_skia_path::Point::from_xy(x, y);
                    tf.map_point(&mut pt);
                    [pt.x as f64, pt.y as f64]
                };

                for seg in p.data().segments() {
                    match seg {
                        usvg::tiny_skia_path::PathSegment::MoveTo(pt) => {
                            if cur_pts.len() >= 2 {
                                out.push(VectorPolyline { points: std::mem::take(&mut cur_pts) });
                            } else {
                                cur_pts.clear();
                            }
                            let tp = apply(pt.x, pt.y);
                            cur = tp;
                            start = tp;
                            cur_pts.push(tp);
                        }
                        usvg::tiny_skia_path::PathSegment::LineTo(pt) => {
                            let tp = apply(pt.x, pt.y);
                            cur = tp;
                            cur_pts.push(tp);
                        }
                        usvg::tiny_skia_path::PathSegment::QuadTo(p1, p2) => {
                            let c1 = apply(p1.x, p1.y);
                            let c2 = apply(p2.x, p2.y);
                            let steps = 8;
                            for i in 1..=steps {
                                let t = i as f64 / steps as f64;
                                let mt = 1.0 - t;
                                let x = mt * mt * cur[0] + 2.0 * mt * t * c1[0] + t * t * c2[0];
                                let y = mt * mt * cur[1] + 2.0 * mt * t * c1[1] + t * t * c2[1];
                                cur_pts.push([x, y]);
                            }
                            cur = c2;
                        }
                        usvg::tiny_skia_path::PathSegment::CubicTo(p1, p2, p3) => {
                            let c1 = apply(p1.x, p1.y);
                            let c2 = apply(p2.x, p2.y);
                            let c3 = apply(p3.x, p3.y);
                            let steps = 10;
                            for i in 1..=steps {
                                let t = i as f64 / steps as f64;
                                let mt = 1.0 - t;
                                let x = mt.powi(3) * cur[0]
                                    + 3.0 * mt.powi(2) * t * c1[0]
                                    + 3.0 * mt * t.powi(2) * c2[0]
                                    + t.powi(3) * c3[0];
                                let y = mt.powi(3) * cur[1]
                                    + 3.0 * mt.powi(2) * t * c1[1]
                                    + 3.0 * mt * t.powi(2) * c2[1]
                                    + t.powi(3) * c3[1];
                                cur_pts.push([x, y]);
                            }
                            cur = c3;
                        }
                        usvg::tiny_skia_path::PathSegment::Close => {
                            if !cur_pts.is_empty() {
                                cur_pts.push(start);
                                out.push(VectorPolyline { points: std::mem::take(&mut cur_pts) });
                            }
                            cur = start;
                        }
                    }
                }
                if cur_pts.len() >= 2 {
                    out.push(VectorPolyline { points: cur_pts });
                }
            }
            _ => {}
        }
    }
}

/// 将重叠或相邻的矢量路径聚类成单个字块/图形
fn cluster_polylines(polylines: &[VectorPolyline], merge_gap: f64) -> Vec<DetectedBox> {
    let items: Vec<(Rect2D, f64)> = polylines
        .iter()
        .filter_map(|pl| {
            let b = pl.bounds();
            if b.is_valid() {
                Some((b, pl.length()))
            } else {
                None
            }
        })
        .collect();

    let mut merged = merge_rect_clusters(&items, merge_gap);
    sort_reading_order(&mut merged);

    merged
        .into_iter()
        .enumerate()
        .map(|(i, (rect, path_len))| DetectedBox {
            label: format!("Shape #{}", i + 1),
            enabled: true,
            rect,
            raw_path_len: path_len,
            quantity: 1,
            color: [130, 215, 255],
            color_layer: 0,
            product_override: None,
            manual_override: None,
        })
        .collect()
}

/// 单轮并查集合并（用于显式指定 merge_gap > 0 时，不做多轮雪球扩张）
fn merge_colored_single_pass(
    items: &[(Rect2D, f64, [u8; 3])],
    margin: f64,
) -> Vec<(Rect2D, f64, [u8; 3])> {
    let n = items.len();
    if n <= 1 {
        return items.to_vec();
    }
    let mut parent: Vec<usize> = (0..n).collect();

    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }

    for i in 0..n {
        for j in (i + 1)..n {
            if items[i].0.intersects_expanded(&items[j].0, margin) {
                let ri = find(&mut parent, i);
                let rj = find(&mut parent, j);
                if ri != rj {
                    parent[ri] = rj;
                }
            }
        }
    }

    let mut groups: HashMap<usize, (Rect2D, f64, [u8; 3])> = HashMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        groups
            .entry(r)
            .and_modify(|(rect, len, _)| {
                *rect = rect.union(&items[i].0);
                *len += items[i].1;
            })
            .or_insert(items[i]);
    }
    groups.into_values().collect()
}

/// 矢量图纸聚类合并（DXF/SVG 多段线组成单个字块，单轮合并避免雪球吞并）
fn merge_rect_clusters(items: &[(Rect2D, f64)], margin: f64) -> Vec<(Rect2D, f64)> {
    let n = items.len();
    if n <= 1 {
        return items.to_vec();
    }
    let mut parent: Vec<usize> = (0..n).collect();

    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }

    for i in 0..n {
        for j in (i + 1)..n {
            if items[i].0.intersects_expanded(&items[j].0, margin) {
                let ri = find(&mut parent, i);
                let rj = find(&mut parent, j);
                if ri != rj {
                    parent[ri] = rj;
                }
            }
        }
    }

    let mut groups: HashMap<usize, (Rect2D, f64)> = HashMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        groups
            .entry(r)
            .and_modify(|(rect, len)| {
                *rect = rect.union(&items[i].0);
                *len += items[i].1;
            })
            .or_insert(items[i]);
    }
    groups.into_values().collect()
}

fn sort_reading_order_colored(items: &mut [(Rect2D, f64, [u8; 3])]) {
    if items.is_empty() {
        return;
    }
    let avg_h = items.iter().map(|(r, _, _)| r.height()).sum::<f64>() / items.len() as f64;
    let row_tol = (avg_h * 0.6).max(1.0);
    // 使用离散行号 + total_cmp 保证严格全序，绝不会在 Rust sort_by 中触发非传递性 panic
    items.sort_by(|a, b| {
        let row_a = (((a.0.min_y + a.0.max_y) * 0.5) / row_tol).floor() as i64;
        let row_b = (((b.0.min_y + b.0.max_y) * 0.5) / row_tol).floor() as i64;
        row_a
            .cmp(&row_b)
            .then_with(|| a.0.min_x.total_cmp(&b.0.min_x))
    });
}

/// 按阅读顺序排序（先按行从上到下，同行内从左到右，严格全序）
fn sort_reading_order(items: &mut [(Rect2D, f64)]) {
    if items.is_empty() {
        return;
    }
    let avg_h = items.iter().map(|(r, _)| r.height()).sum::<f64>() / items.len() as f64;
    let row_tol = (avg_h * 0.6).max(1.0);
    items.sort_by(|a, b| {
        let row_a = (((a.0.min_y + a.0.max_y) * 0.5) / row_tol).floor() as i64;
        let row_b = (((b.0.min_y + b.0.max_y) * 0.5) / row_tol).floor() as i64;
        row_a
            .cmp(&row_b)
            .then_with(|| a.0.min_x.total_cmp(&b.0.min_x))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_image_detect_two_letters() {
        // 构造 200x100 白底图片，画两个黑色方块模拟两个字
        let w = 200usize;
        let h = 100usize;
        let mut rgba = vec![255u8; w * h * 4];
        for y in 20..80 {
            for x in 20..60 {
                let i = (y * w + x) * 4;
                rgba[i] = 10;
                rgba[i + 1] = 10;
                rgba[i + 2] = 10;
            }
            for x in 110..170 {
                let i = (y * w + x) * 4;
                rgba[i] = 10;
                rgba[i + 1] = 10;
                rgba[i + 2] = 10;
            }
        }
        let mut doc = analyze_image_rgba("test.png".to_string(), w, h, rgba, &ImageDetectConfig::default());
        assert_eq!(doc.boxes.len(), 2);
        // 设定总宽为 150cm (像素总宽 170-20 = 150px => 1px = 1cm)
        doc.set_total_width_cm(150.0);
        assert!((doc.boxes[0].width_cm(doc.cm_per_unit) - 40.0).abs() < 1.5);
        assert!((doc.boxes[0].height_cm(doc.cm_per_unit) - 60.0).abs() < 1.5);
        assert!((doc.boxes[1].width_cm(doc.cm_per_unit) - 60.0).abs() < 1.5);
    }

    #[test]
    fn test_filter_red_annotations_and_thin_guide_line() {
        // 模拟用户截图：白底 + 2个蓝色实心图形 + 红色标注线/红字 + 1条细绿参考线
        let w = 400usize;
        let h = 250usize;
        let mut rgba = vec![255u8; w * h * 4];
        let mut set_px = |x: usize, y: usize, r: u8, g: u8, b: u8| {
            let i = (y * w + x) * 4;
            rgba[i] = r;
            rgba[i + 1] = g;
            rgba[i + 2] = b;
            rgba[i + 3] = 255;
        };

        // 蓝色图形 1 (80x90)
        for y in 30..120 {
            for x in 30..110 {
                set_px(x, y, 0, 165, 240);
            }
        }
        // 蓝色图形 2 (70x75)
        for y in 110..185 {
            for x in 220..290 {
                set_px(x, y, 0, 165, 240);
            }
        }
        // 红色标注线与红字块
        for x in 30..110 {
            set_px(x, 135, 230, 20, 20);
            set_px(x, 136, 230, 20, 20);
        }
        for y in 140..155 {
            for x in 50..90 {
                set_px(x, y, 220, 15, 15);
            }
        }
        // 水平细绿参考线 (2px 高，紧贴蓝色图形 1 顶边，验证细参考线被剥离且不会与图形粘连)
        for x in 0..w {
            set_px(x, 28, 0, 220, 100);
            set_px(x, 29, 0, 220, 100);
        }

        let cfg = ImageDetectConfig::default();
        let (boxes, _) = detect_boxes_from_rgba(w, h, &rgba, &cfg, Some(0.12));
        // 应只识别出 2 个蓝色图形，红色标注和绿细线全被自动过滤！
        assert_eq!(boxes.len(), 2);
    }

    #[test]
    fn test_zero_swallow_letters_in_curved_logo_corner() {
        // 模拟用户第3张截图：一个 L 形大 Logo + 右下角空白处放 2 个小字母 W 和 o
        // 零吞并规则必须保证大 Logo 和 W、o 全部独立识别出来（共 3 个），绝不吞掉 W 和 o！
        let w = 300usize;
        let h = 300usize;
        let mut rgba = vec![255u8; w * h * 4];
        let mut fill_rect = |x0: usize, y0: usize, x1: usize, y1: usize| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * w + x) * 4;
                    rgba[i] = 0;
                    rgba[i + 1] = 80;
                    rgba[i + 2] = 160;
                    rgba[i + 3] = 255;
                }
            }
        };
        // L 形大 Logo (顶部横臂 + 左侧竖干，连通为 1 块，外接矩形覆盖 20..260 x 20..260)
        fill_rect(20, 20, 260, 55);
        fill_rect(20, 20, 55, 260);
        // 落在 L 形大 Logo 空白右下角里的独立小字母 W 和 o
        fill_rect(120, 200, 155, 245);
        fill_rect(180, 200, 215, 245);

        let cfg = ImageDetectConfig::default();
        let (boxes, _) = detect_boxes_from_rgba(w, h, &rgba, &cfg, Some(0.1));
        assert_eq!(boxes.len(), 3);
    }

    #[test]
    fn test_reading_order_sort_strict_total_order() {
        // 构造大量不同高度与错落 Y 坐标的矩形，验证排序严格全序、绝不 panic
        let mut items: Vec<(Rect2D, f64, [u8; 3])> = (0..40)
            .map(|i| {
                let y = (i as f64) * 13.7;
                let x = ((40 - i) as f64) * 17.3;
                (
                    Rect2D {
                        min_x: x,
                        min_y: y,
                        max_x: x + 20.0,
                        max_y: y + 30.0,
                    },
                    100.0,
                    [0, 100, 200],
                )
            })
            .collect();
        sort_reading_order_colored(&mut items);
        assert_eq!(items.len(), 40);
    }

    #[test]
    fn test_two_tone_connected_and_circled_r_not_stolen() {
        // 1) 浅蓝+深蓝无缝相连的图形应合成 1 块；2) 浅蓝 r 上方的深蓝 ® (外圈+R) 应保持为独立 2 块（r 和 ®）
        let w = 300usize;
        let h = 250usize;
        let mut rgba = vec![0u8; w * h * 4]; // 透明底，模拟纯净矢量掩膜
        let mut fill = |x0: usize, y0: usize, x1: usize, y1: usize, r: u8, g: u8, b: u8| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * w + x) * 4;
                    rgba[i] = r;
                    rgba[i + 1] = g;
                    rgba[i + 2] = b;
                    rgba[i + 3] = 255;
                }
            }
        };

        // 左侧双色拼接弧臂（浅蓝 20..70 + 深蓝 70..120 无缝相连）
        fill(20, 40, 70, 90, 0, 170, 240);
        fill(70, 40, 120, 90, 0, 80, 160);

        // 右侧浅蓝 r (180..210, 120..210)
        fill(180, 120, 210, 210, 0, 170, 240);

        // 右上方深蓝 ®：外框 (175..225, 40..90) 宽4px 空心方环 + 中心深蓝 R (192..208, 55..75)
        fill(175, 40, 225, 44, 0, 80, 160);
        fill(175, 86, 225, 90, 0, 80, 160);
        fill(175, 40, 179, 90, 0, 80, 160);
        fill(221, 40, 225, 90, 0, 80, 160);
        fill(192, 55, 208, 75, 0, 80, 160);

        // 默认按颜色分开：浅蓝块 + 深蓝块(2块) + 浅蓝r + 深蓝外圈 + 深蓝R = 5块
        let mut cfg = ImageDetectConfig::default();
        let (boxes_split, _) = detect_boxes_from_rgba(w, h, &rgba, &cfg, Some(0.1));
        assert_eq!(boxes_split.len(), 5);

        // 开启「异色相连合并」后：浅蓝+深蓝合为 1 块，总计 4 块
        cfg.merge_adjacent_colors = true;
        let (boxes_merged, _) = detect_boxes_from_rgba(w, h, &rgba, &cfg, Some(0.1));
        assert_eq!(boxes_merged.len(), 4);
    }

    #[test]
    fn test_pdf_exact_15mm_precision_on_huge_sheet() {
        // 模拟 2720mm x 800mm (7710.24 x 2267.72 pt) 超宽广告图纸里的一个 15mm x 15mm (42.5197 pt) 小方块
        // 验证精确矢量回填后尺寸误差 < 0.01 cm（严格为 1.50 x 1.50 cm，不再缩水为 1.4）
        let stream = b"0 0.3 0.7 rg 500 500 42.5197 42.5197 re f\n";
        let pdf_str = format!(
            "%PDF-1.4\n\
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Count 1/Kids[3 0 R]>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 7710.24 2267.72]/Contents 4 0 R>>endobj\n\
4 0 obj<</Length {}>>stream\n{}endstream endobj\n\
xref\n\
0 5\n\
0000000000 65535 f \n\
0000000009 00000 n \n\
0000000054 00000 n \n\
0000000105 00000 n \n\
0000000190 00000 n \n\
trailer<</Size 5/Root 1 0 R>>\n\
startxref\n\
280\n\
%%EOF\n",
            stream.len(),
            std::str::from_utf8(stream).unwrap()
        );
        let tmp = std::env::temp_dir().join("sign_quoter_15mm_exact.pdf");
        std::fs::write(&tmp, pdf_str.as_bytes()).unwrap();
        let doc = load_pdf_page(&tmp, 0, &ImageDetectConfig::default()).expect("加载测试 PDF 应成功");
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(doc.boxes.len(), 1);
        let w_cm = doc.boxes[0].width_cm(doc.cm_per_unit);
        let h_cm = doc.boxes[0].height_cm(doc.cm_per_unit);
        assert!((w_cm - 1.5).abs() < 0.01, "expected 1.50cm, got {:.4}cm", w_cm);
        assert!((h_cm - 1.5).abs() < 0.01, "expected 1.50cm, got {:.4}cm", h_cm);
    }

    #[test]
    fn test_pdf_compound_path_multiple_letters_not_inflated() {
        // 同一条 PDF 复合路径 `f` 中包含 3 个相距很远的 15mm 方块（模拟一整行文字合并在一条路径里）
        // 验证每个方块各自保持 1.50cm，绝不被撑成整行总宽！
        let stream = b"0 0.3 0.7 rg 100 200 42.5197 42.5197 re 500 200 42.5197 42.5197 re 900 200 42.5197 42.5197 re f\n";
        let pdf_str = format!(
            "%PDF-1.4\n\
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
2 0 obj<</Type/Pages/Count 1/Kids[3 0 R]>>endobj\n\
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 1200 600]/Contents 4 0 R>>endobj\n\
4 0 obj<</Length {}>>stream\n{}endstream endobj\n\
xref\n\
0 5\n\
0000000000 65535 f \n\
0000000009 00000 n \n\
0000000054 00000 n \n\
0000000105 00000 n \n\
0000000184 00000 n \n\
trailer<</Size 5/Root 1 0 R>>\n\
startxref\n\
330\n\
%%EOF\n",
            stream.len(),
            std::str::from_utf8(stream).unwrap()
        );
        let tmp = std::env::temp_dir().join("sign_quoter_compound_line.pdf");
        std::fs::write(&tmp, pdf_str.as_bytes()).unwrap();
        let doc = load_pdf_page(&tmp, 0, &ImageDetectConfig::default()).expect("加载复合路径 PDF 应成功");
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(doc.boxes.len(), 3);
        for b in &doc.boxes {
            let w_cm = b.width_cm(doc.cm_per_unit);
            assert!((w_cm - 1.5).abs() < 0.02, "letter width inflated: {:.4}cm", w_cm);
        }
    }
}
