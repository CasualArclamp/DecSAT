// made by CasualArclamp
//! The About window: the version, what the app is, and the links to GitHub and to the donation page.

use eframe::egui::{self, Color32, RichText};

const LINKS: [(&str, &str, &str); 2] = [
    (
        "GITHUB",
        "github.com/CasualArclamp",
        "https://github.com/CasualArclamp",
    ),
    (
        "DONATE",
        "paypal.me/Arclamp",
        "https://www.paypal.me/Arclamp",
    ),
];

/// Show the window while `open` is true. Its close button clears `open`.
pub fn window(ctx: &egui::Context, open: &mut bool) {
    let style = ctx.global_style();
    let (name, head) = if style.visuals.dark_mode {
        (
            Color32::from_rgb(255, 138, 128),
            Color32::from_rgb(255, 176, 40),
        )
    } else {
        (
            Color32::from_rgb(176, 48, 38),
            Color32::from_rgb(140, 84, 0),
        )
    };
    let frame = egui::Frame::window(&style)
        .corner_radius(0)
        .inner_margin(12);
    egui::Window::new("About DecSAT")
        .open(open)
        .frame(frame)
        .resizable(false)
        .collapsible(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            ui.set_width(420.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("DecSAT").color(name).size(18.0).strong());
                ui.weak(env!("CARGO_PKG_VERSION"));
            });
            ui.label("A satellite receiver for software-defined radios and I/Q recordings.");
            ui.weak(concat!(
                "Made by CasualArclamp. Licence: ",
                env!("CARGO_PKG_LICENSE"),
                "."
            ));
            for (title, text, link) in LINKS {
                ui.add_space(8.0);
                ui.label(RichText::new(title).color(head).strong());
                ui.hyperlink_to(text, link).on_hover_text(link);
            }
        });
}
