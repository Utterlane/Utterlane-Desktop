//! Static artwork extracted from the approved app.js (including all 44 landscape curves), settings.js and both theme wordmarks. Never an input meter.
use iced::widget::{Image, Svg, image, svg};
use iced::{Color, ContentFit};
use std::sync::LazyLock;

macro_rules! vector {
    ($file:literal) => {{
        static HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| {
            svg::Handle::from_memory(&include_bytes!(concat!("assets/", $file, ".svg"))[..])
        });
        HANDLE.clone()
    }};
}

macro_rules! glyphs {
    ($($name:ident: $file:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub(super) enum Glyph { $($name),+ }
        impl Glyph {
            pub fn icon(self, size: f32, color: Color) -> Svg<'static> {
                let handle = match self { $(Self::$name => vector!($file)),+ };
                svg(handle).width(size).height(size).style(move |_, _| svg::Style { color: Some(color) })
            }
        }
    };
}
glyphs! {
    Home:"home", History:"history", Folder:"folder", Statistics:"statistics", Settings:"settings", Guide:"guide", Rail:"rail", Hud:"overlay",
    Monitor:"monitor", Mic:"mic", Note:"note", Meeting:"meeting", Lecture:"lecture", Agent:"agent", Copy:"copy", Layers:"layers", Shield:"shield",
    Arrow:"arrow", Chevron:"chevron", Stop:"stop", Upload:"upload", Book:"book", Audio:"audio", Logoff:"logoff",
}

pub(super) fn landscape() -> Svg<'static> {
    svg(vector!("landscape")).content_fit(ContentFit::Fill)
}

pub(super) fn brand(compact: bool, dark: bool) -> Image {
    macro_rules! png {
        ($file:literal) => {{
            static HANDLE: LazyLock<image::Handle> = LazyLock::new(|| {
                image::Handle::from_bytes(&include_bytes!(concat!("assets/", $file, ".png"))[..])
            });
            HANDLE.clone()
        }};
    }
    let handle = match (compact, dark) {
        (true, _) => png!("utterlane-icon"),
        (false, true) => png!("utterlane-wordmark-dark"),
        (false, false) => png!("utterlane-wordmark"),
    };
    image(handle)
        .content_fit(ContentFit::Contain)
        .width(if compact { 37. } else { 146. })
        .height(if compact { 37. } else { 40. })
}

pub(super) fn illustration(kind: Glyph, dark: bool) -> Svg<'static> {
    let handle = match (kind, dark) {
        (Glyph::Meeting, true) => vector!("guide-speakers-dark"),
        (Glyph::Meeting, false) => vector!("guide-speakers-light"),
        (Glyph::Note, true) => vector!("guide-note-dark"),
        (Glyph::Note, false) => vector!("guide-note-light"),
        (_, true) => vector!("guide-speaking-dark"),
        (_, false) => vector!("guide-speaking-light"),
    };
    svg(handle).width(70).height(70)
}
