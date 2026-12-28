// SPDX-License-Identifier: MIT
//! LBF Rec — record the microphone or system audio; markers, trim, WAV/M4A/MP3.
#![windows_subsystem = "windows"]

mod capture;
mod encode;
mod gui;

use lbf_core::{AppPaths, CommonSettings, ToolInfo, settings as cfg};

pub const TOOL: ToolInfo = ToolInfo { id: "rec", name: "LBF Rec", version: env!("CARGO_PKG_VERSION") };
const FTL: &[(&str, &str)] = &[("en", include_str!("../i18n/en/lbfrec.ftl")), ("fa", include_str!("../i18n/fa/lbfrec.ftl"))];

fn main() {
    let paths = AppPaths::new(TOOL.id);
    let mut common: CommonSettings = cfg::load(&paths.common_file);
    if let Ok(l) = std::env::var("LBF_LANG") {
        common.language = Some(l);
    }
    match std::env::var("LBF_THEME").as_deref() {
        Ok("dark") => common.theme = lbf_core::ThemePref::Dark,
        Ok("light") => common.theme = lbf_core::ThemePref::Light,
        _ => {}
    }
    lbf_i18n::init(FTL, common.language.as_deref());
    lbf_core::crash::install(TOOL, &paths);
    let _com = lbf_win::com::ComGuard::sta();
    lbf_ui::init(common.theme);
    gui::run(paths);
}
