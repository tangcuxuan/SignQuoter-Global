# SignQuoter Global

**A lightweight, fast desktop estimator for channel letters, LED neon signs, and custom signage — built in Rust.**

Drag & drop a **PDF, AI, DXF, SVG, or image** (or press `Ctrl+V` to paste a screenshot), automatically detect individual letters/shapes with exact dimensions, and generate an instant **USD quote** in **Imperial (`in` / `ft`)** or **Metric (`mm` / `cm` / `m`)**.

![SignQuoter Global Live Quoting Demo](docs/demo_quote.jpg)

---

## Features

- **Direct Vector & Image Import**: Supports `PDF`, `AI`, `DXF`, `SVG`, `PNG`, `JPG`, `BMP`, `WebP`, plus one-key `Ctrl+V` clipboard screenshot paste.
- **Smart PDF Vector Engine**: Automatically filters red dimension callouts and thin guide lines, separates shapes by color layer, and computes exact vector dimensions. Offline auto-scale calibration recognizes both imperial (`"`, `in`, `ft`, `'`) and metric (`mm`, `cm`, `m`) callouts.
- **USD Pricing & Imperial / Metric Units**:
  - Built-in USD catalog covering **Front-Lit / Halo-Lit / Trimless / Full-Lit / Mini Acrylic / Non-Lit Metal Channel Letters (`$/in`)**, **LED Neon Signs (`$/ft`)**, **UV Printed Acrylic (`$/sq ft`)**, **4ft Foldable Frames & Marquee Bulb Letters (`$/pc` tiered)**, and **Custom USD** styles.
  - Switch seamlessly between `in`, `ft`, `mm`, `cm`, and `m` across canvas tags, ruler, item table, and exported quotes.
- **Interactive Canvas Tools**: 2-point calibration ruler, ROI crop filter, box add/merge/delete, color-layer toggles, eyedropper color filter, and **Batch Style** override (assign different styles to subtext vs. main logo).
- **Custom Price Catalogs**: Export a standard CSV template, edit prices in Excel or Google Sheets, and re-import offline — or use the AI Parser to import any custom Excel/CSV price sheet.
- **Multi-Sign Cart**: Combine multiple sign drawings into a single customer-ready USD summary quote.
- **Optional AI Vision Check & Assistant**: Connect **OpenAI**, **Google Gemini**, **OpenRouter**, **DeepSeek**, or **Local Ollama** (bring your own API key, stored locally) to visually verify drawing scale and adjust quotes via natural language.
- **Bilingual UI (`EN / 中文`)**: English by default, with a one-click language switch in the top-right corner.

---

## Download (Windows)

Go to the [**Releases**](../../releases) page to download the latest build:

- **`SignQuoter-Global-Setup-v1.0.exe`** — Standard Windows installer (creates Desktop & Start Menu shortcuts, supports clean uninstall via Windows Settings).
- **`SignQuoter-Global-Portable-v1.0.zip`** — Portable build, unzip and run `SignQuoter.exe` directly.

---

## Build from Source

Requires [Rust](https://rustup.rs/) (edition 2024):

```bash
cargo build --release --bin sign-quoter-global
```

Run tests:

```bash
cargo test --bin sign-quoter-global
```

---

## Keyboard & Mouse Shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl + V` | Paste screenshot from clipboard |
| `Ctrl + Z` | Undo last manual or AI change |
| `Delete` / `Backspace` | Delete selected item on canvas |
| Double-click canvas | Fit drawing to view |
| Mouse wheel | Zoom at cursor |
| Right / Middle drag | Pan canvas |

---

## Feedback & Contact

Have suggestions, feature requests, or bug reports? Feel free to open an Issue or reach out directly:

- **Email**: `tangcu.xuan@gmail.com`

---

## License

This project is licensed under the **GNU General Public License v3.0 (GPL-3.0)** — see the [LICENSE](LICENSE) file for details.

