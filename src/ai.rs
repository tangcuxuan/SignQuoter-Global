use std::io::Cursor;
use std::time::Duration;

use base64::Engine;
use image::{ImageFormat, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::analyzer::AnalyzedDocument;
use crate::pricing::PriceCatalog;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiProfile {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub supports_vision: bool,
}

impl ApiProfile {
    pub fn presets() -> Vec<ApiProfile> {
        vec![
            ApiProfile {
                name: "OpenAI GPT-4o (Vision)".to_string(),
                base_url: "https://api.openai.com/v1".to_string(),
                api_key: String::new(),
                model: "gpt-4o-mini".to_string(),
                supports_vision: true,
            },
            ApiProfile {
                name: "Google Gemini (OpenAI Compatible, Vision)".to_string(),
                base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
                api_key: String::new(),
                model: "gemini-2.5-flash".to_string(),
                supports_vision: true,
            },
            ApiProfile {
                name: "OpenRouter (Multi-Model Vision)".to_string(),
                base_url: "https://openrouter.ai/api/v1".to_string(),
                api_key: String::new(),
                model: "openai/gpt-4o-mini".to_string(),
                supports_vision: true,
            },
            ApiProfile {
                name: "DeepSeek (Cost-Effective)".to_string(),
                base_url: "https://api.deepseek.com/v1".to_string(),
                api_key: String::new(),
                model: "deepseek-chat".to_string(),
                supports_vision: false,
            },
            ApiProfile {
                name: "Local Ollama".to_string(),
                base_url: "http://127.0.0.1:11434/v1".to_string(),
                api_key: "ollama".to_string(),
                model: "qwen2.5vl:7b".to_string(),
                supports_vision: true,
            },
        ]
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AiAction {
    SetProduct {
        name: String,
        #[serde(default)]
        derivative: Option<String>,
    },
    SetParams {
        #[serde(default)]
        price_multiplier: Option<f64>,
        #[serde(default)]
        power_supply_usd: Option<f64>,
        #[serde(default)]
        custom_unit_price_usd: Option<f64>,
    },
    SetScaleFactor {
        factor: f64,
    },
    SetTotalWidthCm {
        width_cm: f64,
    },
    SetTotalHeightCm {
        height_cm: f64,
    },
    SetTotalWidthIn {
        width_in: f64,
    },
    SetTotalHeightIn {
        height_in: f64,
    },
    SetItemsEnabled {
        /// 1-based indices matching #1, #2... on canvas
        indices: Vec<usize>,
        enabled: bool,
    },
    SetItemsProduct {
        /// 1-based indices; empty/null resets to main product
        indices: Vec<usize>,
        #[serde(default)]
        product_name: Option<String>,
    },
    FilterBySize {
        #[serde(default)]
        min_cm: Option<f64>,
        #[serde(default)]
        max_cm: Option<f64>,
        enabled: bool,
    },
    MergeItems {
        indices: Vec<usize>,
    },
    SetAllQuantity {
        quantity: usize,
    },
    AddItem {
        label: String,
        width_cm: f64,
        height_cm: f64,
        #[serde(default = "default_qty")]
        quantity: usize,
    },
}

fn default_qty() -> usize {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct AiAssistantResponse {
    pub reply: String,
    #[serde(default)]
    pub actions: Vec<AiAction>,
}

#[derive(Debug, Clone)]
pub struct AiCallOutcome {
    pub response: AiAssistantResponse,
    pub raw_assistant_content: String,
    pub cache_hit_tokens: Option<u64>,
    pub prompt_tokens: Option<u64>,
}

/// Static system prompt for maximal prompt-cache hit rate across OpenAI / Gemini / DeepSeek
pub const QUOTE_SYSTEM_PROMPT: &str = r#"You are the AI assistant for SignQuoter Global, a desktop signage and channel-letter estimating tool. Your job is to visually verify drawings and interpret natural-language instructions. NEVER calculate total prices manually — return structured JSON actions so the Rust pricing engine recalculates accurately in USD.
Output STRICTLY one valid JSON object (no extra commentary outside JSON):
{
  "reply": "Brief explanation in the user's language (English by default) of what you found and changed, or a drafted customer quote if requested.",
  "actions": [
    {"op": "set_product", "name": "Product name (fuzzy match existing catalog)", "derivative": "Optional variant name"},
    {"op": "set_params", "price_multiplier": 1.0, "power_supply_usd": 0.0, "custom_unit_price_usd": null},
    {"op": "set_scale_factor", "factor": 2.0},
    {"op": "set_total_width_in", "width_in": 48.0},
    {"op": "set_total_height_in", "height_in": 18.0},
    {"op": "set_total_width_cm", "width_cm": 120.0},
    {"op": "set_total_height_cm", "height_cm": 45.0},
    {"op": "set_items_enabled", "indices": [1, 2], "enabled": false},
    {"op": "set_items_product", "indices": [29, 30], "product_name": "Non-Lit Fabricated Metal Letters"},
    {"op": "filter_by_size", "min_cm": 10.0, "max_cm": null, "enabled": true},
    {"op": "merge_items", "indices": [1, 2, 3]},
    {"op": "set_all_quantity", "quantity": 2},
    {"op": "add_item", "label": "Extra Item", "width_cm": 30.0, "height_cm": 30.0, "quantity": 1}
  ]
}
Rules:
1. All indices are 1-based (#1, #2... shown on the annotated drawing preview).
2. If an annotated preview image with green boxes is attached, check any dimension callouts on the drawing (e.g., 48", 24 in, 8 ft, 770 mm, 2.5 m) against the current item table; if the scale is off, fix it with set_scale_factor, set_total_width_in, or set_total_width_cm.
3. NEVER disable actual fabricated sign elements! Keep ®/©/™ symbols, periods (.), commas (,), dots over i/j/ä/ö/ü, and customer logos enabled.
4. Only disable clearly non-fabricated items (red dimension callouts, ruler lines, full background backboards, raceway bars, title-block borders) using set_items_enabled(enabled: false). When unsure, keep them enabled and ask the user in reply."#;

pub fn test_connection(profile: &ApiProfile) -> Result<String, String> {
    if profile.base_url.trim().is_empty() || profile.model.trim().is_empty() {
        return Err("Please enter Base URL and Model name first".to_string());
    }
    let body = json!({
        "model": profile.model.trim(),
        "messages": [{"role": "user", "content": "Reply with OK only."}],
        "max_tokens": 16
    });
    let (reply, _, _) = post_chat_completion(profile, body, 20)?;
    Ok(format!("Connected! Model replied: {}", reply.trim()))
}

pub fn fetch_models(profile: &ApiProfile) -> Result<Vec<String>, String> {
    let raw_base = profile.base_url.trim().trim_end_matches('/');
    if raw_base.is_empty() {
        return Err("Please enter Base URL first".to_string());
    }
    let base = raw_base
        .strip_suffix("/chat/completions")
        .unwrap_or(raw_base)
        .trim_end_matches('/');
    let url = if base.ends_with("/models") {
        base.to_string()
    } else {
        format!("{}/models", base)
    };

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build();
    let mut req = agent.get(&url);
    if !profile.api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", profile.api_key.trim()));
    }

    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let err_txt = r.into_string().unwrap_or_default();
            return Err(format!(
                "Failed to fetch models (HTTP {}): {}",
                code,
                err_txt.chars().take(180).collect::<String>()
            ));
        }
        Err(e) => return Err(format!("Network error: {}", e)),
    };

    let v: Value = resp
        .into_json()
        .map_err(|e| format!("Failed to parse models JSON: {}", e))?;

    let mut models = Vec::new();
    if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(|x| x.as_str()) {
                models.push(id.to_string());
            }
        }
    } else if let Some(arr) = v.get("models").and_then(|d| d.as_array()) {
        for item in arr {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|x| x.as_str())
            {
                models.push(id.to_string());
            }
        }
    }

    models.sort();
    models.dedup();
    if models.is_empty() {
        return Err("Endpoint succeeded, but no model IDs were found in response".to_string());
    }
    Ok(models)
}

pub fn call_quote_assistant_multiturn(
    profile: &ApiProfile,
    messages: Vec<Value>,
) -> Result<AiCallOutcome, String> {
    let body = json!({
        "model": profile.model.trim(),
        "messages": messages,
        "temperature": 0.1
    });

    let (raw, cache_hit_tokens, prompt_tokens) = post_chat_completion(profile, body, 180)?;
    let json_str = extract_json_block(&raw);
    let response = serde_json::from_str::<AiAssistantResponse>(json_str).map_err(|e| {
        format!(
            "Failed to parse AI JSON response: {} (first 120 chars: {})",
            e,
            raw.chars().take(120).collect::<String>()
        )
    })?;
    Ok(AiCallOutcome {
        response,
        raw_assistant_content: raw,
        cache_hit_tokens,
        prompt_tokens,
    })
}

pub fn call_ai_parse_price_table(
    profile: &ApiProfile,
    spreadsheet_text: &str,
) -> Result<PriceCatalog, String> {
    let system_prompt = r#"You are a signage price-sheet parser. Convert any raw Excel/CSV sign price sheet into strict JSON (output JSON only, no explanation):
{
  "products": [
    {
      "name": "Front-Lit Channel Letters",
      "group": "Channel Letters ($/in)",
      "environment": "Outdoor / Indoor",
      "min_height_mm": 100.0,
      "max_height_mm": null,
      "min_stroke_mm": 20.0,
      "install_methods": "Flush mount, stud mount...",
      "material": "Acrylic face, stainless steel return...",
      "thicknesses": ["40mm", "60mm", "80mm"],
      "backplates": "Raceway / Aluminum",
      "pricing_mode": "PerInchUsd",
      "tiers": [{"max_val": 20.0, "unit_price": 2.50}, {"max_val": null, "unit_price": 3.00}],
      "derivatives": [
        {"name": "Standard", "note": "", "thickness_delta_mm": 0, "custom_tiers": null}
      ],
      "has_control_box_option": false,
      "notes": "Up to 20 in: $2.50/in; over 20 in: $3.00/in"
    }
  ]
}
pricing_mode must be one of: "PerInchUsd", "PerCmUsd", "PerFootUsd", "PerMeterUsd", "PerSqftUsd", "PerSqmUsd", "TieredPieceUsd", "CustomUsd".
All unit_price values MUST be in USD. Sort tiers ascending by max_val, with null for the top unlimited tier."#;

    let clipped: String = spreadsheet_text.chars().take(16000).collect();
    let body = json!({
        "model": profile.model.trim(),
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": format!("Parse the following raw price sheet into JSON:\n\n{}", clipped)}
        ],
        "temperature": 0.0
    });

    let (raw, _, _) = post_chat_completion(profile, body, 90)?;
    let json_str = extract_json_block(&raw);
    let cat: PriceCatalog = serde_json::from_str(json_str)
        .map_err(|e| format!("Failed to parse AI price-sheet JSON: {}", e))?;
    if cat.products.is_empty() {
        return Err("AI could not extract any valid products from this spreadsheet".to_string());
    }
    Ok(cat)
}

fn post_chat_completion(
    profile: &ApiProfile,
    body: Value,
    timeout_secs: u64,
) -> Result<(String, Option<u64>, Option<u64>), String> {
    let base = profile.base_url.trim().trim_end_matches('/');
    let url = if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{}/chat/completions", base)
    };

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(timeout_secs))
        .timeout_write(Duration::from_secs(60))
        .build();

    let mut req = agent.post(&url).set("Content-Type", "application/json");
    if !profile.api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", profile.api_key.trim()));
    }

    let resp = match req.send_json(body) {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let err_txt = r.into_string().unwrap_or_default();
            return Err(format!(
                "API error HTTP {}: {}",
                code,
                err_txt.chars().take(200).collect::<String>()
            ));
        }
        Err(e) => return Err(format!("Network request failed: {}", e)),
    };

    let v: Value = resp
        .into_json()
        .map_err(|e| format!("Failed to decode API response JSON: {}", e))?;

    let prompt_tokens = v.pointer("/usage/prompt_tokens").and_then(|x| x.as_u64());
    let cache_hit_tokens = v
        .pointer("/usage/prompt_cache_hit_tokens")
        .or_else(|| v.pointer("/usage/prompt_tokens_details/cached_tokens"))
        .and_then(|x| x.as_u64());

    let content = v
        .pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "API response missing choices[0].message.content".to_string())?;

    Ok((content, cache_hit_tokens, prompt_tokens))
}

fn extract_json_block(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            return rest[..end].trim();
        }
    }
    if let Some(start) = trimmed.find("```") {
        let rest = &trimmed[start + 3..];
        if let Some(end) = rest.find("```") {
            return rest[..end].trim();
        }
    }
    if let (Some(l), Some(r)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if r >= l {
            return &trimmed[l..=r];
        }
    }
    trimmed
}

pub fn build_annotated_preview_base64(doc: &AnalyzedDocument) -> Option<String> {
    let (w, h, rgba) = doc.image_rgba.as_ref()?;
    if *w == 0 || *h == 0 {
        return None;
    }

    let max_dim = (*w).max(*h) as f64;
    let scale = if max_dim > 800.0 { 800.0 / max_dim } else { 1.0 };
    let nw = ((*w as f64 * scale).round() as u32).max(1);
    let nh = ((*h as f64 * scale).round() as u32).max(1);

    let mut img = RgbaImage::new(nw, nh);
    for ny in 0..nh {
        let oy = ((ny as f64 / scale) as usize).min(*h - 1);
        for nx in 0..nw {
            let ox = ((nx as f64 / scale) as usize).min(*w - 1);
            let idx = (oy * (*w) + ox) * 4;
            img.put_pixel(nx, ny, Rgba([rgba[idx], rgba[idx + 1], rgba[idx + 2], 255]));
        }
    }

    for (i, b) in doc.boxes.iter().enumerate() {
        let x0 = ((b.rect.min_x * scale).round() as i32).clamp(0, nw as i32 - 1) as u32;
        let y0 = ((b.rect.min_y * scale).round() as i32).clamp(0, nh as i32 - 1) as u32;
        let x1 = ((b.rect.max_x * scale).round() as i32).clamp(0, nw as i32 - 1) as u32;
        let y1 = ((b.rect.max_y * scale).round() as i32).clamp(0, nh as i32 - 1) as u32;
        let col = if b.enabled {
            Rgba([0, 200, 90, 255])
        } else {
            Rgba([160, 160, 160, 255])
        };
        draw_rect_outline(&mut img, x0, y0, x1, y1, col);
        draw_tiny_number_badge(&mut img, x0, y0.saturating_sub(9), i + 1, col);
    }

    let rgb_img = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let mut buf = Cursor::new(Vec::new());
    rgb_img.write_to(&mut buf, ImageFormat::Jpeg).ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(buf.into_inner()))
}

fn draw_rect_outline(img: &mut RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32, col: Rgba<u8>) {
    let (w, h) = img.dimensions();
    for x in x0..=x1.min(w - 1) {
        if y0 < h { img.put_pixel(x, y0, col); }
        if y1 < h { img.put_pixel(x, y1, col); }
    }
    for y in y0..=y1.min(h - 1) {
        if x0 < w { img.put_pixel(x0, y, col); }
        if x1 < w { img.put_pixel(x1, y, col); }
    }
}

fn draw_tiny_number_badge(img: &mut RgbaImage, x: u32, y: u32, num: usize, col: Rgba<u8>) {
    const DIGITS: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111],
        [0b010, 0b110, 0b010, 0b010, 0b111],
        [0b111, 0b001, 0b111, 0b100, 0b111],
        [0b111, 0b001, 0b111, 0b001, 0b111],
        [0b101, 0b101, 0b111, 0b001, 0b001],
        [0b111, 0b100, 0b111, 0b001, 0b111],
        [0b111, 0b100, 0b111, 0b101, 0b111],
        [0b111, 0b001, 0b001, 0b010, 0b010],
        [0b111, 0b101, 0b111, 0b101, 0b111],
        [0b111, 0b101, 0b111, 0b001, 0b111],
    ];
    let s = num.to_string();
    let badge_w = (s.len() as u32) * 4 + 3;
    let badge_h = 7u32;
    let (iw, ih) = img.dimensions();
    let bg = Rgba([20, 24, 30, 255]);
    for dy in 0..badge_h {
        for dx in 0..badge_w {
            if x + dx < iw && y + dy < ih {
                img.put_pixel(x + dx, y + dy, bg);
            }
        }
    }
    let mut cx = x + 2;
    for ch in s.chars() {
        if let Some(d) = ch.to_digit(10) {
            let pat = DIGITS[d as usize];
            for (ry, row) in pat.iter().enumerate() {
                for rx in 0..3 {
                    if (row >> (2 - rx)) & 1 == 1 {
                        let px = cx + rx as u32;
                        let py = y + 1 + ry as u32;
                        if px < iw && py < ih {
                            img.put_pixel(px, py, col);
                        }
                    }
                }
            }
            cx += 4;
        }
    }
}
