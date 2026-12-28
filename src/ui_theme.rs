//! Design system pour Lunii & FLAM Studio (eframe/egui 0.29).
//! - `AppTheme::Dark` : Proposition A « Studio Sombre Pro » (Ardoise + Ambre FLAM + Bleu ciel)
//! - `AppTheme::Light` : Bonus « Atelier Chaleureux Clair » (Crème + Terracotta + Émeraude)

use eframe::egui::{self, Color32, Margin, Rounding, Stroke, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppTheme {
    Dark,
    Light,
}

impl AppTheme {
    pub fn toggle(self) -> Self {
        match self {
            AppTheme::Dark => AppTheme::Light,
            AppTheme::Light => AppTheme::Dark,
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            AppTheme::Dark => "☀",
            AppTheme::Light => "☾",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            AppTheme::Dark => "Passer en thème Clair (Atelier Chaleureux)",
            AppTheme::Light => "Passer en thème Sombre (Studio Pro)",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: Color32,
    pub sidebar_bg: Color32,
    pub card_bg: Color32,
    pub card_stroke: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent2: Color32,
    pub success: Color32,
    pub warning: Color32,
    #[allow(dead_code)]
    pub danger: Color32,
    pub nav_active_bg: Color32,
    pub nav_hover_bg: Color32,
    pub input_bg: Color32,
    pub is_dark: bool,
}

pub fn palette(theme: AppTheme) -> Palette {
    match theme {
        AppTheme::Dark => Palette {
            bg: Color32::from_rgb(0x0D, 0x15, 0x26),            // #0D1526
            sidebar_bg: Color32::from_rgb(0x11, 0x19, 0x2B),    // #11192B
            card_bg: Color32::from_rgb(0x17, 0x21, 0x34),       // #172134
            card_stroke: Color32::from_rgb(0x28, 0x35, 0x4A),   // #28354A
            text: Color32::from_rgb(0xF8, 0xFA, 0xFC),          // #F8FAFC
            muted: Color32::from_rgb(0x94, 0xA3, 0xB8),         // #94A3B8
            accent: Color32::from_rgb(0xF5, 0x9E, 0x0B),        // #F59E0B
            accent_text: Color32::from_rgb(0x0F, 0x17, 0x2A),   // #0F172A
            accent2: Color32::from_rgb(0x38, 0xBD, 0xF8),       // #38BDF8
            success: Color32::from_rgb(0x22, 0xC5, 0x5E),       // #22C55E
            warning: Color32::from_rgb(0xFB, 0xBF, 0x24),       // #FBBF24
            danger: Color32::from_rgb(0xEF, 0x44, 0x44),        // #EF4444
            nav_active_bg: Color32::from_rgba_unmultiplied(0xF5, 0x9E, 0x0B, 0x26),
            nav_hover_bg: Color32::from_rgb(0x1E, 0x2A, 0x40),  // #1E2A40
            input_bg: Color32::from_rgb(0x0B, 0x12, 0x20),      // #0B1220
            is_dark: true,
        },
        AppTheme::Light => Palette {
            bg: Color32::from_rgb(0xFA, 0xF7, 0xF2),            // #FAF7F2
            sidebar_bg: Color32::from_rgb(0xF2, 0xED, 0xE2),    // #F2EDE2
            card_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),       // #FFFFFF
            card_stroke: Color32::from_rgb(0xE4, 0xDE, 0xD2),   // #E4DED2
            text: Color32::from_rgb(0x1C, 0x19, 0x17),          // #1C1917
            muted: Color32::from_rgb(0x78, 0x71, 0x6C),         // #78716C
            accent: Color32::from_rgb(0xEA, 0x58, 0x0C),        // #EA580C
            accent_text: Color32::from_rgb(0xFF, 0xFF, 0xFF),   // #FFFFFF
            accent2: Color32::from_rgb(0x05, 0x96, 0x69),       // #059669
            success: Color32::from_rgb(0x16, 0xA3, 0x4A),       // #16A34A
            warning: Color32::from_rgb(0xD9, 0x77, 0x06),       // #D97706
            danger: Color32::from_rgb(0xDC, 0x26, 0x26),        // #DC2626
            nav_active_bg: Color32::from_rgba_unmultiplied(0xEA, 0x58, 0x0C, 0x1C),
            nav_hover_bg: Color32::from_rgb(0xE8, 0xE2, 0xD5),  // #E8E2D5
            input_bg: Color32::from_rgb(0xF7, 0xF3, 0xEC),      // #F7F3EC
            is_dark: false,
        },
    }
}

/// Charge Segoe UI / Segoe UI Symbol sur Windows pour un rendu net sans carrés `□`.
pub fn install_clean_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        ("segoe_ui", "C:\\Windows\\Fonts\\segoeui.ttf"),
        ("segoe_sym", "C:\\Windows\\Fonts\\seguisym.ttf"),
    ];
    let mut loaded_ui = false;
    let mut loaded_sym = false;

    for (name, path) in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_owned(), egui::FontData::from_owned(bytes));
            if name == "segoe_ui" {
                loaded_ui = true;
            } else {
                loaded_sym = true;
            }
        }
    }

    if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        if loaded_ui {
            prop.insert(0, "segoe_ui".to_owned());
        }
        if loaded_sym {
            prop.push("segoe_sym".to_owned());
        }
    }
    if loaded_sym {
        if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            mono.push("segoe_sym".to_owned());
        }
    }

    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &egui::Context, theme: AppTheme) {
    let p = palette(theme);
    let mut visuals = match theme {
        AppTheme::Dark => egui::Visuals::dark(),
        AppTheme::Light => egui::Visuals::light(),
    };

    visuals.panel_fill = p.bg;
    visuals.window_fill = p.card_bg;
    visuals.extreme_bg_color = p.input_bg;
    visuals.faint_bg_color = p.nav_hover_bg;
    visuals.code_bg_color = p.input_bg;
    visuals.override_text_color = Some(p.text);
    visuals.window_rounding = Rounding::same(10.0);
    visuals.menu_rounding = Rounding::same(8.0);
    visuals.window_stroke = Stroke::new(1.0_f32, p.card_stroke);

    visuals.selection.bg_fill = p.accent.linear_multiply(0.28);
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);

    visuals.widgets.noninteractive.bg_fill = p.card_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.card_stroke);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.noninteractive.rounding = Rounding::same(8.0);

    visuals.widgets.inactive.bg_fill = p.nav_hover_bg;
    visuals.widgets.inactive.weak_bg_fill = p.nav_hover_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.card_stroke);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.inactive.rounding = Rounding::same(8.0);

    visuals.widgets.hovered.bg_fill = p.card_bg;
    visuals.widgets.hovered.weak_bg_fill = p.card_bg;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent2);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.hovered.rounding = Rounding::same(8.0);

    // IMPORTANT egui 0.29 : `ui.strong(...)` lit `widgets.active.fg_stroke.color` !
    // On garde donc `p.text` ici pour que tous les titres/strong restent bien lisibles.
    visuals.widgets.active.bg_fill = p.nav_hover_bg;
    visuals.widgets.active.weak_bg_fill = p.nav_hover_bg;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.active.rounding = Rounding::same(8.0);

    visuals.widgets.open.bg_fill = p.card_bg;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, p.accent2);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.open.rounding = Rounding::same(8.0);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.button_padding = Vec2::new(11.0, 6.0);
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.indent = 14.0;
    ctx.set_style(style);
}

pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::none()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0_f32, p.card_stroke))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::same(14.0))
}

pub fn sidebar_frame(p: &Palette) -> egui::Frame {
    egui::Frame::none()
        .fill(p.sidebar_bg)
        .stroke(Stroke::new(1.0_f32, p.card_stroke))
        .inner_margin(Margin::symmetric(12.0, 14.0))
}

pub fn primary_button<'a>(text: impl Into<String>, p: &Palette) -> egui::Button<'a> {
    let rt = egui::RichText::new(text.into())
        .strong()
        .size(14.0)
        .color(p.accent_text);
    egui::Button::new(rt)
        .fill(p.accent)
        .stroke(Stroke::new(1.0_f32, p.accent))
        .rounding(Rounding::same(10.0))
}

/// Dessine le logo onde audio coloré (bleu ciel + ambre FLAM) façon maquette Studio.
pub fn draw_brand_icon(ui: &mut egui::Ui, p: &Palette) {
    let size = Vec2::new(34.0, 34.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(9.0), p.input_bg);
    painter.rect_stroke(rect, Rounding::same(9.0), Stroke::new(1.0_f32, p.card_stroke));

    let bars = [
        (0.24, 0.34, p.accent2),
        (0.41, 0.62, p.accent2),
        (0.58, 0.46, p.accent),
        (0.75, 0.70, p.accent),
    ];
    for (fx, fh, color) in bars {
        let x = rect.left() + rect.width() * fx;
        let half_h = (rect.height() * fh) * 0.5;
        let bar = egui::Rect::from_center_size(
            egui::pos2(x, rect.center().y),
            Vec2::new(3.2, half_h * 2.0),
        );
        painter.rect_filled(bar, Rounding::same(2.0), color);
    }
}

/// Bouton de navigation de sidebar avec icône vectorielle nette (zéro emoji manquant).
/// `icon_kind`: 0 = Podcasts (ondes RSS), 1 = Atelier Packs (grille 2x2),
/// 2 = Histoire IA (étoile), 3 = Ma FLAM USB (console), 4 = Paramètres (engrenage).
pub fn sidebar_nav_item(
    ui: &mut egui::Ui,
    active: bool,
    icon_kind: u8,
    label: &str,
    p: &Palette,
) -> egui::Response {
    let desired = Vec2::new(ui.available_width(), 38.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if active {
            p.nav_active_bg
        } else if resp.hovered() {
            p.nav_hover_bg
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, Rounding::same(9.0), bg);
        if active {
            let stroke_col = if p.is_dark {
                Color32::from_rgba_unmultiplied(0xF5, 0x9E, 0x0B, 0x55)
            } else {
                Color32::from_rgba_unmultiplied(0xEA, 0x58, 0x0C, 0x55)
            };
            ui.painter()
                .rect_stroke(rect, Rounding::same(9.0), Stroke::new(1.0_f32, stroke_col));
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 1.0, rect.top() + 8.0),
                Vec2::new(3.5, rect.height() - 16.0),
            );
            ui.painter().rect_filled(bar, Rounding::same(2.0), p.accent);
        }

        let icon_col = if active {
            p.accent
        } else if resp.hovered() {
            p.text
        } else {
            p.muted
        };
        let ic = egui::pos2(rect.left() + 21.0, rect.center().y);
        let painter = ui.painter();
        let st = Stroke::new(1.6_f32, icon_col);
        match icon_kind {
            0 => {
                // RSS waves
                painter.circle_filled(egui::pos2(ic.x - 4.0, ic.y + 4.0), 1.8, icon_col);
                painter.line_segment([egui::pos2(ic.x - 5.0, ic.y - 1.0), egui::pos2(ic.x, ic.y - 1.0)], st);
                painter.line_segment([egui::pos2(ic.x, ic.y - 1.0), egui::pos2(ic.x + 1.0, ic.y + 5.0)], st);
                painter.line_segment([egui::pos2(ic.x - 5.0, ic.y - 5.5), egui::pos2(ic.x + 3.5, ic.y - 5.5)], st);
                painter.line_segment([egui::pos2(ic.x + 3.5, ic.y - 5.5), egui::pos2(ic.x + 5.5, ic.y + 5.0)], st);
            }
            1 => {
                // 2x2 grid
                for (dx, dy) in [(-4.0, -4.0), (4.0, -4.0), (-4.0, 4.0), (4.0, 4.0)] {
                    let sq = egui::Rect::from_center_size(egui::pos2(ic.x + dx, ic.y + dy), Vec2::splat(5.5));
                    painter.rect_stroke(sq, Rounding::same(1.2), Stroke::new(1.5_f32, icon_col));
                }
            }
            2 => {
                // AI spark / diamond star
                painter.line_segment([egui::pos2(ic.x, ic.y - 6.5), egui::pos2(ic.x, ic.y + 6.5)], st);
                painter.line_segment([egui::pos2(ic.x - 6.5, ic.y), egui::pos2(ic.x + 6.5, ic.y)], st);
                painter.circle_filled(ic, 2.2, icon_col);
                painter.circle_filled(egui::pos2(ic.x + 5.2, ic.y - 4.8), 1.3, icon_col);
            }
            3 => {
                // FLAM device outline
                let dev = egui::Rect::from_center_size(ic, Vec2::new(13.0, 11.0));
                painter.rect_stroke(dev, Rounding::same(2.5), Stroke::new(1.5_f32, icon_col));
                painter.rect_filled(
                    egui::Rect::from_center_size(egui::pos2(ic.x, ic.y - 0.5), Vec2::new(8.0, 5.0)),
                    Rounding::same(1.0),
                    icon_col.linear_multiply(0.35),
                );
            }
            _ => {
                // Gear ring
                painter.circle_stroke(ic, 4.2, Stroke::new(1.6_f32, icon_col));
                painter.circle_filled(ic, 1.5, icon_col);
                for k in 0..6 {
                    let ang = k as f32 * std::f32::consts::TAU / 6.0;
                    let p1 = egui::pos2(ic.x + ang.cos() * 4.5, ic.y + ang.sin() * 4.5);
                    let p2 = egui::pos2(ic.x + ang.cos() * 6.8, ic.y + ang.sin() * 6.8);
                    painter.line_segment([p1, p2], Stroke::new(1.8_f32, icon_col));
                }
            }
        }

        let fg = if active {
            p.accent
        } else if resp.hovered() {
            p.text
        } else {
            p.muted
        };
        let font_id = egui::FontId::proportional(14.0);
        painter.text(
            egui::pos2(rect.left() + 40.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            font_id,
            fg,
        );
    }
    resp
}

/// Barre segmentée pleine largeur fidèle à la maquette A :
/// `[ FLAM Couleur (.plain.pk) | Lunii STUdio (.zip) ]`
pub fn segmented_format_bar(ui: &mut egui::Ui, is_flam: &mut bool, p: &Palette) -> bool {
    let mut changed = false;
    let total_w = ui.available_width();
    let h = 38.0;
    let (outer, _) = ui.allocate_exact_size(Vec2::new(total_w, h), egui::Sense::hover());
    ui.painter()
        .rect_filled(outer, Rounding::same(10.0), p.input_bg);
    ui.painter()
        .rect_stroke(outer, Rounding::same(10.0), Stroke::new(1.0_f32, p.card_stroke));

    let pad = 3.0;
    let half_w = (total_w - pad * 2.0) * 0.5;
    let left_rect = egui::Rect::from_min_size(
        egui::pos2(outer.left() + pad, outer.top() + pad),
        Vec2::new(half_w, h - pad * 2.0),
    );
    let right_rect = egui::Rect::from_min_size(
        egui::pos2(left_rect.right(), outer.top() + pad),
        Vec2::new(half_w, h - pad * 2.0),
    );

    let r_left = ui.interact(left_rect, ui.id().with("seg_flam"), egui::Sense::click());
    let r_right = ui.interact(right_rect, ui.id().with("seg_lunii"), egui::Sense::click());

    if r_left.clicked() && !*is_flam {
        *is_flam = true;
        changed = true;
    }
    if r_right.clicked() && *is_flam {
        *is_flam = false;
        changed = true;
    }

    for (rect, active, hovered, label) in [
        (left_rect, *is_flam, r_left.hovered(), "FLAM Couleur (.plain.pk)"),
        (right_rect, !*is_flam, r_right.hovered(), "Lunii STUdio (.zip)"),
    ] {
        if active {
            ui.painter()
                .rect_filled(rect, Rounding::same(8.0), p.accent);
        } else if hovered {
            ui.painter()
                .rect_filled(rect, Rounding::same(8.0), p.nav_hover_bg);
        }
        let fg = if active { p.accent_text } else { p.text };
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.5),
            fg,
        );
    }

    changed
}

/// Puce arrondie colorée pour les thèmes et presets rapides.
pub fn tag_chip(ui: &mut egui::Ui, text: &str, active: bool, accent: Color32, p: &Palette) {
    let fill = if active {
        accent.linear_multiply(0.18)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active {
        Stroke::new(1.2_f32, accent)
    } else {
        Stroke::new(1.0_f32, p.card_stroke)
    };
    let fg = if active { accent } else { p.muted };
    egui::Frame::none()
        .fill(fill)
        .stroke(stroke)
        .rounding(Rounding::same(14.0))
        .inner_margin(Margin::symmetric(10.0, 3.0))
        .show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(text).small().color(fg)).extend());
        });
}

pub fn pill_badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::symmetric(9.0, 3.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).small().strong().color(fg));
        });
}
