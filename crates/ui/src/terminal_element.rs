//! Custom `gpui::Element` rendering the terminal grid with:
//! - Device-pixel snapping (`scale_factor`)
//! - Row-level shaping cache (skipping unchanged rows for 120 FPS)
//! - Merged background quads + selection / search-match / inverted block cursor
//! - Geometric box-drawing / block quads
//! - OSC 133 exit-code gutter markers
//! - Hint-mode overlay badges for URLs, paths, and git SHAs

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use gpui::{
    App, Bounds, Element, ElementId, ElementInputHandler, Font, FontFallbacks, FontStyle,
    FontWeight, GlobalElementId, Hsla, InspectorElementId, LayoutId, PaintQuad, Pixels, Point,
    Rgba, ShapedLine, SharedString, StrikethroughStyle, Style, TextAlign, TextRun, UnderlineStyle,
    Window, fill, outline, point, px, relative, size,
};
use term::{CellFlags, CursorShapeKind, RenderSnapshot, RgbColor, ShellViMode};
use vim::{GridPos, HintMatch, LineId, Mode, Selection, SelectionKind};

use crate::terminal_view::TerminalView;

pub struct TerminalElement {
    view: gpui::Entity<TerminalView>,
}

impl TerminalElement {
    pub fn new(view: gpui::Entity<TerminalView>) -> Self {
        Self { view }
    }
}

pub struct GridMetrics {
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub font_size: Pixels,
    pub font_family: SharedString,
    pub font_fallbacks: Option<FontFallbacks>,
}

#[derive(Clone)]
pub struct CachedRun {
    pub col_offset: usize,
    pub line: ShapedLine,
}

/// Per-pane row-level shaped-line cache keyed by `(row_content_hash, overlay_hash)`.
#[derive(Default)]
pub struct RowShapeCache {
    entries: HashMap<(u64, u64), Vec<CachedRun>>,
    epoch: u64,
}

impl RowShapeCache {
    pub fn invalidate(&mut self) {
        self.entries.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub fn get(&self, key: (u64, u64)) -> Option<&[CachedRun]> {
        self.entries.get(&key).map(Vec::as_slice)
    }

    pub fn insert(&mut self, key: (u64, u64), runs: Vec<CachedRun>) {
        if self.entries.len() >= 512 {
            self.entries.clear();
        }
        self.entries.insert(key, runs);
    }
}

struct PositionedLine {
    origin: Point<Pixels>,
    line: ShapedLine,
}

pub struct TerminalPrepaintState {
    metrics: GridMetrics,
    bg_quads: Vec<PaintQuad>,
    gutter_quads: Vec<PaintQuad>,
    box_quads: Vec<PaintQuad>,
    text_lines: Vec<PositionedLine>,
    overlay_quad: Option<PaintQuad>,
    hint_quads: Vec<PaintQuad>,
    hint_labels: Vec<PositionedLine>,
    prepaint_us: u64,
}

#[derive(Copy, Clone)]
struct ActiveCursor {
    row: usize,
    col: usize,
    shape: CursorShapeKind,
    color: RgbColor,
    inverted_fg: RgbColor,
}

#[inline]
fn snap_px(logical: f32, scale: f32) -> Pixels {
    px(((logical * scale).round() / scale).max(1.0 / scale))
}

#[inline]
fn rgb_to_hsla(c: RgbColor) -> Hsla {
    Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
    .into()
}

fn default_mono_font(configured: Option<&str>) -> (SharedString, Option<FontFallbacks>) {
    #[cfg(target_os = "windows")]
    let (default_family, fallbacks) = (
        "Cascadia Mono",
        vec![
            "Consolas".to_string(),
            "JetBrains Mono".to_string(),
            "Courier New".to_string(),
        ],
    );
    #[cfg(target_os = "macos")]
    let (default_family, fallbacks) = ("Menlo", vec!["SF Mono".to_string(), "Monaco".to_string()]);
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let (default_family, fallbacks) = (
        "DejaVu Sans Mono",
        vec!["Liberation Mono".to_string(), "Monospace".to_string()],
    );

    let family: SharedString = configured
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_family)
        .to_string()
        .into();
    (family, Some(FontFallbacks::from_fonts(fallbacks)))
}

impl Element for TerminalElement {
    type RequestLayoutState = GridMetrics;
    type PrepaintState = TerminalPrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name("viminal-terminal-grid".into()))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let scale = window.scale_factor();
        let (cfg_family, cfg_size, cfg_line_height) = {
            let v = self.view.read(cx);
            v.font_settings()
        };
        let (font_family, font_fallbacks) = default_mono_font(cfg_family.as_deref());
        let font_size = px(cfg_size.clamp(8.0, 48.0));
        let base_font = Font {
            family: font_family.clone(),
            fallbacks: font_fallbacks.clone(),
            ..Font::default()
        };
        let font_id = window.text_system().resolve_font(&base_font);
        let raw_cell_w = window
            .text_system()
            .advance(font_id, font_size, 'm')
            .map(|s| f32::from(s.width))
            .unwrap_or(8.4);
        let cell_width = snap_px(raw_cell_w, scale);
        let line_height = snap_px(
            f32::from(font_size) * cfg_line_height.clamp(1.0, 2.2),
            scale,
        );

        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();

        let layout_id = window.request_layout(style, [], cx);
        (
            layout_id,
            GridMetrics {
                cell_width,
                line_height,
                font_size,
                font_family,
                font_fallbacks,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        metrics: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let t0 = Instant::now();
        let cw = f32::from(metrics.cell_width);
        let lh = f32::from(metrics.line_height);
        let gutter_px = 4.0f32;
        let usable_w = (f32::from(bounds.size.width) - gutter_px).max(cw * 2.0);
        let new_cols = (usable_w / cw).floor().max(2.0) as usize;
        let new_rows = (f32::from(bounds.size.height) / lh).floor().max(1.0) as usize;

        let (
            snapshot,
            vim_mode,
            shell_mode,
            vim_cursor,
            selection,
            search_matches,
            selection_bg,
            gutter_marks,
            hints,
            hint_input,
            is_focused,
            hovered_hyperlink_id,
        ) = self.view.update(cx, |view, _cx| {
            view.ensure_size(
                new_cols,
                new_rows,
                cw.round().max(1.0) as u16,
                lh.round().max(1.0) as u16,
            );
            view.refresh_snapshot(bounds, metrics.cell_width, metrics.line_height);
            (
                view.snapshot().clone(),
                view.vim_mode(),
                view.shell_vi_mode(),
                view.vim_cursor(),
                view.vim_selection(),
                view.visible_search_matches(),
                view.selection_bg(),
                view.gutter_marks(),
                view.active_hints().to_vec(),
                view.hint_input().to_string(),
                view.is_pane_focused(),
                view.hovered_hyperlink_id(),
            )
        });

        let active_cursor =
            resolve_active_cursor(&snapshot, vim_mode, shell_mode, vim_cursor, is_focused);
        let block_cursor = active_cursor.filter(|c| c.shape == CursorShapeKind::Block);

        let search_bg = RgbColor::from_hex(0xe0af68);
        let search_fg = RgbColor::from_hex(0x15161e);

        let mut bg_quads = Vec::with_capacity(snapshot.rows * 4);
        let mut gutter_quads = Vec::new();
        let mut box_quads = Vec::new();
        let mut text_lines = Vec::with_capacity(snapshot.rows * 2);

        let origin_x = f32::from(bounds.origin.x) + gutter_px;
        let origin_y = f32::from(bounds.origin.y);
        let default_bg = snapshot.default_bg;

        for row in 0..snapshot.rows {
            let row_cells = snapshot.row_cells(row);
            let row_y = origin_y + (row as f32) * lh;
            let row_line_id = viewport_row_to_line_id(&snapshot, row);

            // OSC 133 exit-code gutter bar
            if let Some(&(_, exit_code)) = gutter_marks.iter().find(|(lid, _)| *lid == row_line_id)
            {
                let bar_color = if exit_code == 0 {
                    RgbColor::from_hex(0x9ece6a)
                } else {
                    RgbColor::from_hex(0xf7768e)
                };
                gutter_quads.push(fill(
                    Bounds::new(
                        point(bounds.origin.x, px(row_y + 2.0)),
                        size(px(2.5), px((lh - 4.0).max(2.0))),
                    ),
                    rgb_to_hsla(bar_color),
                ));
            }

            // Pass 1: Merged background quads (selection, search, solid block cursor)
            let mut col = 0;
            while col < snapshot.cols {
                let eff_bg = effective_cell_bg(
                    row_cells[col].bg,
                    row,
                    row_line_id,
                    col,
                    selection.as_ref(),
                    &search_matches,
                    block_cursor.as_ref(),
                    selection_bg,
                    search_bg,
                );
                let mut end = col + 1;
                while end < snapshot.cols {
                    let next_bg = effective_cell_bg(
                        row_cells[end].bg,
                        row,
                        row_line_id,
                        end,
                        selection.as_ref(),
                        &search_matches,
                        block_cursor.as_ref(),
                        selection_bg,
                        search_bg,
                    );
                    if next_bg == eff_bg {
                        end += 1;
                    } else {
                        break;
                    }
                }
                if eff_bg != default_bg {
                    bg_quads.push(fill(
                        Bounds::new(
                            point(px(origin_x + (col as f32) * cw), px(row_y)),
                            size(px(((end - col) as f32) * cw), metrics.line_height),
                        ),
                        rgb_to_hsla(eff_bg),
                    ));
                }
                col = end;
            }

            // Pass 2: Box-drawing quads (always emitted cheaply without shaping) + row-cached text shaping
            for (c_idx, cell) in row_cells.iter().enumerate() {
                if cell.zw_len == 0 && is_geometric_box_char(cell.ch) {
                    let cell_fg = effective_cell_fg(
                        cell.fg,
                        row,
                        row_line_id,
                        c_idx,
                        &search_matches,
                        block_cursor.as_ref(),
                        search_fg,
                    );
                    let cell_bounds = Bounds::new(
                        point(px(origin_x + (c_idx as f32) * cw), px(row_y)),
                        size(metrics.cell_width, metrics.line_height),
                    );
                    emit_box_drawing_quads(
                        cell.ch,
                        cell_bounds,
                        rgb_to_hsla(cell_fg),
                        window.scale_factor(),
                        &mut box_quads,
                    );
                }
                if let Some(hover_id) = hovered_hyperlink_id
                    && cell.hyperlink == Some(hover_id)
                {
                    let ul_h = (1.0 / window.scale_factor().max(1.0)).max(1.0);
                    box_quads.push(fill(
                        Bounds::new(
                            point(px(origin_x + (c_idx as f32) * cw), px(row_y + lh - ul_h)),
                            size(metrics.cell_width, px(ul_h)),
                        ),
                        rgb_to_hsla(cell.fg),
                    ));
                }
            }

            let overlay_hash =
                compute_row_overlay_hash(row, row_line_id, block_cursor.as_ref(), &search_matches);
            let cache_key = (snapshot.row_hashes[row], overlay_hash);

            let cached = self
                .view
                .read(cx)
                .row_cache()
                .get(cache_key)
                .map(|slice| slice.to_vec());

            let row_runs = if let Some(hit) = cached {
                hit
            } else {
                let shaped_runs = shape_row_runs(
                    &snapshot,
                    row,
                    row_line_id,
                    metrics,
                    &search_matches,
                    block_cursor.as_ref(),
                    search_fg,
                    window,
                );
                self.view.update(cx, |view, _| {
                    view.row_cache_mut().insert(cache_key, shaped_runs.clone());
                });
                shaped_runs
            };

            for run in row_runs {
                text_lines.push(PositionedLine {
                    origin: point(px(origin_x + (run.col_offset as f32) * cw), px(row_y)),
                    line: run.line,
                });
            }
        }

        // Non-block cursor overlay (Beam / Underline / HollowBlock)
        let overlay_quad = active_cursor.and_then(|cur| {
            let x = origin_x + (cur.col as f32) * cw;
            let y = origin_y + (cur.row as f32) * lh;
            let color = rgb_to_hsla(cur.color);
            match cur.shape {
                CursorShapeKind::Block | CursorShapeKind::Hidden => None,
                CursorShapeKind::Beam => Some(fill(
                    Bounds::new(point(px(x), px(y)), size(px(2.0), px(lh))),
                    color,
                )),
                CursorShapeKind::Underline => Some(fill(
                    Bounds::new(point(px(x), px(y + lh - 2.0)), size(px(cw), px(2.0))),
                    color,
                )),
                CursorShapeKind::HollowBlock => Some(outline(
                    Bounds::new(point(px(x), px(y)), size(px(cw), px(lh))),
                    color,
                    gpui::BorderStyle::Solid,
                )),
            }
        });

        // Hint-mode label badges
        let mut hint_quads = Vec::new();
        let mut hint_labels = Vec::new();
        if vim_mode == Mode::Hint {
            build_hint_overlays(
                &snapshot,
                &hints,
                &hint_input,
                origin_x,
                origin_y,
                cw,
                lh,
                metrics,
                window,
                &mut hint_quads,
                &mut hint_labels,
            );
        }

        let prepaint_us = t0.elapsed().as_micros() as u64;
        TerminalPrepaintState {
            metrics: GridMetrics {
                cell_width: metrics.cell_width,
                line_height: metrics.line_height,
                font_size: metrics.font_size,
                font_family: metrics.font_family.clone(),
                font_fallbacks: metrics.font_fallbacks.clone(),
            },
            bg_quads,
            gutter_quads,
            box_quads,
            text_lines,
            overlay_quad,
            hint_quads,
            hint_labels,
            prepaint_us,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let t_paint = Instant::now();
        let focus_handle = self.view.read(cx).focus_handle().clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        let bg = rgb_to_hsla(self.view.read(cx).snapshot().default_bg);
        window.paint_quad(fill(bounds, bg));

        for quad in prepaint.bg_quads.drain(..) {
            window.paint_quad(quad);
        }
        for quad in prepaint.gutter_quads.drain(..) {
            window.paint_quad(quad);
        }
        for quad in prepaint.box_quads.drain(..) {
            window.paint_quad(quad);
        }

        let lh = prepaint.metrics.line_height;
        for item in prepaint.text_lines.drain(..) {
            let _ = item
                .line
                .paint(item.origin, lh, TextAlign::Left, None, window, cx);
        }

        if let Some(cursor) = prepaint.overlay_quad.take() {
            window.paint_quad(cursor);
        }

        for quad in prepaint.hint_quads.drain(..) {
            window.paint_quad(quad);
        }
        for label in prepaint.hint_labels.drain(..) {
            let _ = label
                .line
                .paint(label.origin, lh, TextAlign::Left, None, window, cx);
        }

        let total_us = prepaint.prepaint_us + t_paint.elapsed().as_micros() as u64;
        self.view.update(cx, |view, _cx| {
            view.record_frame_time_us(total_us);
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn shape_row_runs(
    snapshot: &RenderSnapshot,
    row: usize,
    row_line_id: LineId,
    metrics: &GridMetrics,
    search_matches: &[(GridPos, GridPos)],
    block_cursor: Option<&ActiveCursor>,
    search_fg: RgbColor,
    window: &mut Window,
) -> Vec<CachedRun> {
    let row_cells = snapshot.row_cells(row);
    let mut out = Vec::new();
    let mut col = 0;

    while col < snapshot.cols {
        let cell = &row_cells[col];
        if cell.flags.contains(CellFlags::WIDE_CHAR_SPACER)
            || cell.flags.contains(CellFlags::LEADING_WIDE_SPACER)
        {
            col += 1;
            continue;
        }
        if cell.ch == ' ' && cell.zw_len == 0 && !has_text_decoration(cell.flags) {
            col += 1;
            continue;
        }
        if cell.zw_len == 0 && is_geometric_box_char(cell.ch) {
            col += 1;
            continue;
        }

        let cell_fg = effective_cell_fg(
            cell.fg,
            row,
            row_line_id,
            col,
            search_matches,
            block_cursor,
            search_fg,
        );

        // Wide / non-ASCII / combining clusters -> pinned individually at col
        if cell.flags.contains(CellFlags::WIDE_CHAR) || cell.zw_len > 0 || !cell.ch.is_ascii() {
            let mut cluster = String::with_capacity(8);
            cluster.push(cell.ch);
            for &zw in snapshot.zerowidth(cell) {
                cluster.push(zw);
            }
            let run = build_text_run(
                cluster.len(),
                &metrics.font_family,
                &metrics.font_fallbacks,
                cell_fg,
                cell.flags,
                cell.underline_color,
            );
            let shaped = window.text_system().shape_line(
                SharedString::from(cluster),
                metrics.font_size,
                &[run],
                None,
            );
            out.push(CachedRun {
                col_offset: col,
                line: shaped,
            });
            col += if cell.flags.contains(CellFlags::WIDE_CHAR) {
                2
            } else {
                1
            };
            continue;
        }

        // Contiguous printable ASCII run
        let run_start_col = col;
        let mut text = String::new();
        let mut runs: Vec<TextRun> = Vec::new();

        while col < snapshot.cols {
            let c = &row_cells[col];
            if c.flags.contains(CellFlags::WIDE_CHAR)
                || c.flags.contains(CellFlags::WIDE_CHAR_SPACER)
                || c.flags.contains(CellFlags::LEADING_WIDE_SPACER)
                || c.zw_len > 0
                || !c.ch.is_ascii()
                || is_geometric_box_char(c.ch)
            {
                break;
            }
            if c.ch == ' ' && !has_text_decoration(c.flags) {
                let mut gap = 0;
                while col + gap < snapshot.cols
                    && row_cells[col + gap].ch == ' '
                    && row_cells[col + gap].zw_len == 0
                    && !has_text_decoration(row_cells[col + gap].flags)
                {
                    gap += 1;
                }
                if gap >= 4 || col + gap >= snapshot.cols {
                    break;
                }
            }

            let style_start = text.len();
            let style_fg = effective_cell_fg(
                c.fg,
                row,
                row_line_id,
                col,
                search_matches,
                block_cursor,
                search_fg,
            );
            let style_flags = c.flags;
            let style_ul_color = c.underline_color;
            while col < snapshot.cols {
                let cur = &row_cells[col];
                let cur_fg = effective_cell_fg(
                    cur.fg,
                    row,
                    row_line_id,
                    col,
                    search_matches,
                    block_cursor,
                    search_fg,
                );
                if cur_fg != style_fg
                    || cur.flags != style_flags
                    || cur.underline_color != style_ul_color
                    || cur.zw_len > 0
                    || !cur.ch.is_ascii()
                    || is_geometric_box_char(cur.ch)
                {
                    break;
                }
                text.push(cur.ch);
                col += 1;
            }
            let seg_len = text.len() - style_start;
            if seg_len > 0 {
                runs.push(build_text_run(
                    seg_len,
                    &metrics.font_family,
                    &metrics.font_fallbacks,
                    style_fg,
                    style_flags,
                    style_ul_color,
                ));
            }
        }

        if !text.is_empty() {
            let shaped = window.text_system().shape_line(
                SharedString::from(text),
                metrics.font_size,
                &runs,
                Some(metrics.cell_width),
            );
            out.push(CachedRun {
                col_offset: run_start_col,
                line: shaped,
            });
        }
    }

    out
}

fn compute_row_overlay_hash(
    row: usize,
    row_line_id: LineId,
    block_cursor: Option<&ActiveCursor>,
    search_matches: &[(GridPos, GridPos)],
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(c) = block_cursor
        && c.row == row
    {
        1u8.hash(&mut h);
        c.col.hash(&mut h);
        c.inverted_fg.to_u32_rgb().hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    for &(start, end) in search_matches {
        if row_line_id >= start.line && row_line_id <= end.line {
            start.line.0.hash(&mut h);
            start.col.hash(&mut h);
            end.line.0.hash(&mut h);
            end.col.hash(&mut h);
        }
    }
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn build_hint_overlays(
    snapshot: &RenderSnapshot,
    hints: &[HintMatch],
    hint_input: &str,
    origin_x: f32,
    origin_y: f32,
    cw: f32,
    lh: f32,
    metrics: &GridMetrics,
    window: &mut Window,
    quads: &mut Vec<PaintQuad>,
    labels: &mut Vec<PositionedLine>,
) {
    let badge_bg = RgbColor::from_hex(0xff9e64);
    let badge_fg = RgbColor::from_hex(0x15161e);
    for hint in hints {
        if !hint_input.is_empty() && !hint.label.starts_with(hint_input) {
            continue;
        }
        let Some(vp_row) = snapshot.line_id_to_viewport_row(hint.start.line) else {
            continue;
        };
        let x = origin_x + (hint.start.col as f32) * cw;
        let y = origin_y + (vp_row as f32) * lh;
        let label_len = hint.label.len().max(1);
        quads.push(fill(
            Bounds::new(
                point(px(x), px(y)),
                size(px(label_len as f32 * cw + 4.0), px(lh)),
            ),
            rgb_to_hsla(badge_bg),
        ));
        let run = TextRun {
            len: hint.label.len(),
            font: Font {
                family: metrics.font_family.clone(),
                fallbacks: metrics.font_fallbacks.clone(),
                weight: FontWeight::BOLD,
                ..Font::default()
            },
            color: rgb_to_hsla(badge_fg),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(
            SharedString::from(hint.label.clone()),
            metrics.font_size,
            &[run],
            Some(metrics.cell_width),
        );
        labels.push(PositionedLine {
            origin: point(px(x + 2.0), px(y)),
            line: shaped,
        });
    }
}

fn resolve_active_cursor(
    snapshot: &RenderSnapshot,
    vim_mode: Mode,
    shell_mode: ShellViMode,
    vim_cursor: GridPos,
    is_focused: bool,
) -> Option<ActiveCursor> {
    let dark_fg = RgbColor::from_hex(0x15161e);
    match vim_mode {
        Mode::Terminal => {
            let cur = snapshot.cursor?;
            let row = cur.viewport_row?;
            if cur.shape == CursorShapeKind::Hidden {
                return None;
            }
            if !is_focused {
                return Some(ActiveCursor {
                    row,
                    col: cur.col,
                    shape: CursorShapeKind::HollowBlock,
                    color: RgbColor::from_hex(0x565f89),
                    inverted_fg: dark_fg,
                });
            }
            if snapshot.tui_active() {
                return Some(ActiveCursor {
                    row,
                    col: cur.col,
                    shape: cur.shape,
                    color: RgbColor::from_hex(0xc0caf5),
                    inverted_fg: dark_fg,
                });
            }
            let (shape, color) = match shell_mode {
                ShellViMode::Normal => (CursorShapeKind::Block, RgbColor::from_hex(0x7aa2f7)),
                ShellViMode::Insert => (CursorShapeKind::Beam, RgbColor::from_hex(0x9ece6a)),
                ShellViMode::Visual => (CursorShapeKind::HollowBlock, RgbColor::from_hex(0xbb9af7)),
                ShellViMode::Replace => (CursorShapeKind::Underline, RgbColor::from_hex(0xf7768e)),
                ShellViMode::Unknown => (cur.shape, RgbColor::from_hex(0xc0caf5)),
            };
            Some(ActiveCursor {
                row,
                col: cur.col,
                shape,
                color,
                inverted_fg: dark_fg,
            })
        }
        Mode::Normal | Mode::Search { .. } | Mode::CommandLine | Mode::Hint => {
            let row = snapshot.line_id_to_viewport_row(vim_cursor.line)?;
            Some(ActiveCursor {
                row,
                col: vim_cursor.col,
                shape: if is_focused {
                    CursorShapeKind::Block
                } else {
                    CursorShapeKind::HollowBlock
                },
                color: RgbColor::from_hex(0x7dcfff),
                inverted_fg: dark_fg,
            })
        }
        Mode::Visual | Mode::VisualLine | Mode::VisualBlock => {
            let row = snapshot.line_id_to_viewport_row(vim_cursor.line)?;
            Some(ActiveCursor {
                row,
                col: vim_cursor.col,
                shape: CursorShapeKind::HollowBlock,
                color: RgbColor::from_hex(0xbb9af7),
                inverted_fg: dark_fg,
            })
        }
    }
}

fn viewport_row_to_line_id(snapshot: &RenderSnapshot, row: usize) -> LineId {
    let top = snapshot
        .history_size
        .saturating_sub(snapshot.display_offset) as u64;
    LineId(top + row as u64)
}

#[allow(clippy::too_many_arguments)]
fn effective_cell_bg(
    cell_bg: RgbColor,
    row: usize,
    line: LineId,
    col: usize,
    selection: Option<&Selection>,
    search_matches: &[(GridPos, GridPos)],
    block_cursor: Option<&ActiveCursor>,
    selection_bg: RgbColor,
    search_bg: RgbColor,
) -> RgbColor {
    if let Some(cur) = block_cursor
        && cur.row == row
        && cur.col == col
    {
        return cur.color;
    }
    if let Some(sel) = selection
        && cell_in_selection(sel, line, col)
    {
        return selection_bg;
    }
    if cell_in_matches(search_matches, line, col) {
        return search_bg;
    }
    cell_bg
}

fn effective_cell_fg(
    cell_fg: RgbColor,
    row: usize,
    line: LineId,
    col: usize,
    search_matches: &[(GridPos, GridPos)],
    block_cursor: Option<&ActiveCursor>,
    search_fg: RgbColor,
) -> RgbColor {
    if let Some(cur) = block_cursor
        && cur.row == row
        && cur.col == col
    {
        return cur.inverted_fg;
    }
    if cell_in_matches(search_matches, line, col) {
        return search_fg;
    }
    cell_fg
}

fn cell_in_matches(matches: &[(GridPos, GridPos)], line: LineId, col: usize) -> bool {
    let pos = GridPos::new(line, col);
    matches
        .iter()
        .any(|&(start, end)| pos >= start && pos <= end)
}

fn cell_in_selection(sel: &Selection, line: LineId, col: usize) -> bool {
    let (start, end) = if (sel.anchor.line, sel.anchor.col) <= (sel.cursor.line, sel.cursor.col) {
        (sel.anchor, sel.cursor)
    } else {
        (sel.cursor, sel.anchor)
    };
    if line < start.line || line > end.line {
        return false;
    }
    match sel.kind {
        SelectionKind::Line => true,
        SelectionKind::Block => {
            let left = sel.anchor.col.min(sel.cursor.col);
            let right = sel.anchor.col.max(sel.cursor.col);
            if sel.block_to_eol {
                col >= left
            } else {
                col >= left && col <= right
            }
        }
        SelectionKind::Char => {
            if start.line == end.line {
                col >= start.col && col <= end.col
            } else if line == start.line {
                col >= start.col
            } else if line == end.line {
                col <= end.col
            } else {
                true
            }
        }
    }
}

fn has_text_decoration(flags: CellFlags) -> bool {
    flags.intersects(
        CellFlags::UNDERLINE
            | CellFlags::DOUBLE_UNDERLINE
            | CellFlags::UNDERCURL
            | CellFlags::DOTTED_UNDERLINE
            | CellFlags::DASHED_UNDERLINE
            | CellFlags::STRIKEOUT,
    )
}

fn build_text_run(
    len: usize,
    family: &SharedString,
    fallbacks: &Option<FontFallbacks>,
    fg: RgbColor,
    flags: CellFlags,
    ul_color: Option<RgbColor>,
) -> TextRun {
    let color = rgb_to_hsla(fg);
    let font = Font {
        family: family.clone(),
        fallbacks: fallbacks.clone(),
        weight: if flags.contains(CellFlags::BOLD) {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if flags.contains(CellFlags::ITALIC) {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        ..Font::default()
    };
    let underline = if flags.intersects(
        CellFlags::UNDERLINE
            | CellFlags::DOUBLE_UNDERLINE
            | CellFlags::UNDERCURL
            | CellFlags::DOTTED_UNDERLINE
            | CellFlags::DASHED_UNDERLINE,
    ) {
        Some(UnderlineStyle {
            color: Some(ul_color.map(rgb_to_hsla).unwrap_or(color)),
            thickness: px(1.0),
            wavy: flags.contains(CellFlags::UNDERCURL),
        })
    } else {
        None
    };
    let strikethrough = if flags.contains(CellFlags::STRIKEOUT) {
        Some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(color),
        })
    } else {
        None
    };

    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline,
        strikethrough,
    }
}

fn is_geometric_box_char(ch: char) -> bool {
    matches!(
        ch,
        '─' | '━'
            | '│'
            | '┃'
            | '┌'
            | '┏'
            | '┐'
            | '┓'
            | '└'
            | '┗'
            | '┘'
            | '┛'
            | '├'
            | '┣'
            | '┤'
            | '┫'
            | '┬'
            | '┳'
            | '┴'
            | '┻'
            | '┼'
            | '╋'
            | '█'
            | '▀'
            | '▄'
            | '▌'
            | '▐'
            | '░'
            | '▒'
            | '▓'
    )
}

fn emit_box_drawing_quads(
    ch: char,
    bounds: Bounds<Pixels>,
    color: Hsla,
    scale: f32,
    out: &mut Vec<PaintQuad>,
) {
    let x = f32::from(bounds.origin.x);
    let y = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);

    match ch {
        '█' => {
            out.push(fill(bounds, color));
            return;
        }
        '▀' => {
            out.push(fill(
                Bounds::new(point(px(x), px(y)), size(px(w), px(h * 0.5))),
                color,
            ));
            return;
        }
        '▄' => {
            out.push(fill(
                Bounds::new(point(px(x), px(y + h * 0.5)), size(px(w), px(h * 0.5))),
                color,
            ));
            return;
        }
        '▌' => {
            out.push(fill(
                Bounds::new(point(px(x), px(y)), size(px(w * 0.5), px(h))),
                color,
            ));
            return;
        }
        '▐' => {
            out.push(fill(
                Bounds::new(point(px(x + w * 0.5), px(y)), size(px(w * 0.5), px(h))),
                color,
            ));
            return;
        }
        '░' | '▒' | '▓' => {
            let alpha = match ch {
                '░' => 0.25,
                '▒' => 0.50,
                _ => 0.75,
            };
            let mut c = color;
            c.a *= alpha;
            out.push(fill(bounds, c));
            return;
        }
        _ => {}
    }

    let heavy = matches!(
        ch,
        '━' | '┃' | '┏' | '┓' | '┗' | '┛' | '┣' | '┫' | '┳' | '┻' | '╋'
    );
    let t = f32::from(snap_px(if heavy { 2.0 } else { 1.0 }, scale));
    let cx = x + ((w - t) * 0.5).floor();
    let cy = y + ((h - t) * 0.5).floor();

    let (up, down, left, right) = match ch {
        '─' | '━' => (false, false, true, true),
        '│' | '┃' => (true, true, false, false),
        '┌' | '┏' => (false, true, false, true),
        '┐' | '┓' => (false, true, true, false),
        '└' | '┗' => (true, false, false, true),
        '┘' | '┛' => (true, false, true, false),
        '├' | '┣' => (true, true, false, true),
        '┤' | '┫' => (true, true, true, false),
        '┬' | '┳' => (false, true, true, true),
        '┴' | '┻' => (true, false, true, true),
        '┼' | '╋' => (true, true, true, true),
        _ => (false, false, false, false),
    };

    if left {
        out.push(fill(
            Bounds::new(point(px(x), px(cy)), size(px(cx - x + t), px(t))),
            color,
        ));
    }
    if right {
        out.push(fill(
            Bounds::new(point(px(cx), px(cy)), size(px((x + w) - cx), px(t))),
            color,
        ));
    }
    if up {
        out.push(fill(
            Bounds::new(point(px(cx), px(y)), size(px(t), px(cy - y + t))),
            color,
        ));
    }
    if down {
        out.push(fill(
            Bounds::new(point(px(cx), px(cy)), size(px(t), px((y + h) - cy))),
            color,
        ));
    }
}
