//! Reusable quant-aware model card. Settings and the onboarding wizard share this layout; each caller supplies its own message wrapper.

use crate::workspace::{Look, keyboard_pick_list, named_action_button, standard_button_widget};
use iced::{
    Border, Color, Element, Fill, Font, Theme, color, font,
    widget::{Column, Text, column, container, row, text},
};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(crate) struct VariantData {
    pub id: String,
    pub quant: String,
    pub bytes: Option<u64>,
    pub sha256: Option<String>,
    pub source: String,
    pub ready: bool,
    pub ram_mib: Option<u32>,
    pub ram_measured: bool,
    pub installable: bool,
    pub architecture: Option<String>,
}

impl VariantData {
    pub fn label(&self, enabled: bool) -> String {
        if enabled {
            format!("{} (enabled)", self.quant)
        } else if self.ready {
            format!("{} (ready)", self.quant)
        } else if !self.installable {
            format!("{} (unavailable)", self.quant)
        } else {
            self.quant.clone()
        }
    }

    fn size(&self) -> String {
        self.bytes
            .map_or_else(|| "Size not declared".into(), model_size)
    }

    fn ram(&self) -> String {
        self.ram_mib.map_or_else(
            || "RAM not measured".into(),
            |mib| {
                let value = if mib >= 1024 {
                    format!("{:.1} GB", f64::from(mib) / 1024.0)
                } else {
                    format!("{mib} MB")
                };
                if self.ram_measured {
                    format!("{value} RAM measured")
                } else {
                    format!("≈ {value} RAM")
                }
            },
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CardData {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub license: Option<String>,
    pub guidance: Option<String>,
    pub user_added: bool,
    pub speaker: bool,
    pub variants: Vec<VariantData>,
    pub selected: String,
    pub enabled: Option<String>,
    pub remove_repo: Option<String>,
}

impl CardData {
    pub fn selected_variant(&self) -> Option<&VariantData> {
        self.variants
            .iter()
            .find(|variant| variant.id == self.selected)
            .or_else(|| self.variants.first())
    }
}

#[derive(Clone, Debug)]
pub(crate) enum CardMessage {
    Choose(String),
    Activate(String),
    Confirm(String),
    Cancel,
    Remove,
}

pub(crate) fn action_id(key: &str) -> iced::widget::Id {
    format!("model-card-action-{}", sanitize(key)).into()
}

pub(crate) fn remove_id(key: &str) -> iced::widget::Id {
    format!("model-card-remove-{}", sanitize(key)).into()
}

pub(crate) fn confirm_id(key: &str) -> iced::widget::Id {
    format!("model-card-confirm-{}", sanitize(key)).into()
}

pub(crate) fn cancel_id(key: &str) -> iced::widget::Id {
    format!("model-card-cancel-{}", sanitize(key)).into()
}

fn sanitize(key: &str) -> String {
    key.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

#[derive(Clone)]
struct QuantChoice {
    id: String,
    label: String,
}

impl PartialEq for QuantChoice {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl ToString for QuantChoice {
    fn to_string(&self) -> String {
        self.label.clone()
    }
}

fn pair(theme: &Theme, light: Color, dark: Color) -> Color {
    if theme.extended_palette().is_dark {
        dark
    } else {
        light
    }
}

fn heading<'a>(label: impl Into<String>, size: u16) -> Text<'a> {
    text(label.into()).size(f32::from(size)).font(Font {
        weight: font::Weight::Semibold,
        ..Font::DEFAULT
    })
}

fn hint<'a>(label: impl Into<String>) -> Text<'a> {
    text(label.into())
        .size(12)
        .style(|theme| iced::widget::text::Style {
            color: Some(pair(theme, color!(0x617088), color!(0xADBAD0))),
        })
}

fn card_style(theme: &Theme) -> container::Style {
    container::Style::default()
        .color(pair(theme, color!(0x15263F), color!(0xE9EFFC)))
        .background(pair(theme, Color::WHITE, color!(0x182438)))
        .border(Border {
            color: pair(theme, color!(0xE5EAF3), color!(0x29374D)),
            width: 1.0,
            radius: 14.0.into(),
        })
}

fn confirmation_style(theme: &Theme) -> container::Style {
    container::Style::default()
        .color(pair(theme, color!(0x233E61), color!(0xD6E5FF)))
        .background(pair(theme, color!(0xEAF1FF), color!(0x233954)))
        .border(Border {
            color: pair(theme, color!(0x748198), color!(0x8393AA)),
            width: 1.0,
            radius: 10.0.into(),
        })
}

fn model_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{:.0} MB", bytes as f64 / 1_000_000.0)
    }
}

/// Render one model card. `confirmation` is used by the onboarding wizard for the inline download confirmation; Settings keeps its existing modal confirmation and passes `None`.
pub(crate) fn card<M: Clone + 'static>(
    data: &CardData,
    controls_enabled: bool,
    busy: bool,
    confirmation: Option<&VariantData>,
    on: Arc<dyn Fn(CardMessage) -> M>,
) -> Element<'static, M> {
    let selected = data.selected_variant();
    let selected_id = selected
        .map(|variant| variant.id.clone())
        .unwrap_or_default();
    let mut body = Column::new().spacing(9);
    let mut title = row![heading(data.title.clone(), 18)]
        .align_y(iced::Center)
        .spacing(8);
    if data.user_added {
        title = title.push(
            container(
                text("User-added")
                    .size(11)
                    .style(|theme| iced::widget::text::Style {
                        color: Some(pair(theme, color!(0x233E61), color!(0xD6E5FF))),
                    }),
            )
            .padding([2, 7])
            .style(|theme| {
                container::Style::default().background(pair(
                    theme,
                    color!(0xEAF1FF),
                    color!(0x233954),
                ))
            }),
        );
    }
    body = body.push(title);
    let license = data.license.as_deref().unwrap_or("License not stated");
    body = body.push(hint(format!("{} · {license}", data.subtitle)));
    if let Some(guidance) = data
        .guidance
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        body = body.push(hint(guidance).wrapping(iced::widget::text::Wrapping::WordOrGlyph));
    }

    let choices: Vec<QuantChoice> = data
        .variants
        .iter()
        .map(|variant| QuantChoice {
            id: variant.id.clone(),
            label: variant.label(data.enabled.as_deref() == Some(variant.id.as_str())),
        })
        .collect();
    let selected_choice = choices
        .iter()
        .find(|choice| choice.id == selected_id)
        .cloned();
    let choose = on.clone();
    body = body.push(keyboard_pick_list(
        choices,
        selected_choice,
        "Choose a quant",
        move |choice| choose(CardMessage::Choose(choice.id)),
    ));

    if let Some(variant) = selected {
        let status = if data.enabled.as_deref() == Some(variant.id.as_str()) {
            "Enabled"
        } else if variant.ready {
            "Ready"
        } else if !variant.installable {
            "Unavailable"
        } else {
            "Not downloaded"
        };
        body =
            body.push(text(format!("{status} · {} · {}", variant.size(), variant.ram())).size(12));
        if !variant.installable {
            let message = if variant.sha256.is_none() {
                "The repository did not declare an LFS SHA-256. This file cannot be verified, so it cannot be installed.".to_owned()
            } else if let Some(architecture) = &variant.architecture {
                format!("Architecture {architecture} is not supported by this build.")
            } else {
                "This file is not installable.".to_owned()
            };
            body = body.push(hint(message));
        } else if let Some(architecture) = &variant.architecture
            && data.subtitle.contains("Added model")
        {
            body = body.push(hint(format!("Architecture: {architecture}")));
        }
        body = body.push(
            text(variant.source.clone())
                .size(11)
                .style(|theme| iced::widget::text::Style {
                    color: Some(pair(theme, color!(0x617088), color!(0xADBAD0))),
                })
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
        );

        let (label, look) = if data.enabled.as_deref() == Some(variant.id.as_str()) {
            ("Enabled", Look::Command)
        } else if variant.ready {
            ("Enable", Look::Primary)
        } else if variant.installable {
            ("Download and enable", Look::Primary)
        } else {
            ("Unavailable", Look::Command)
        };
        let actionable = controls_enabled && !busy && label != "Enabled" && label != "Unavailable";
        let action = actionable.then(|| on(CardMessage::Activate(variant.id.clone())));
        let mut actions = row![named_action_button(
            action_id(&data.key),
            standard_button_widget(label, look, false),
            action,
        )]
        .spacing(8);
        if data.remove_repo.is_some() && controls_enabled && !busy {
            actions = actions.push(named_action_button(
                remove_id(&data.key),
                standard_button_widget("Remove…", Look::Command, false),
                Some(on(CardMessage::Remove)),
            ));
        }
        body = body.push(actions.wrap());
    } else {
        body = body.push(hint("This card has no available quant."));
    }

    if let Some(variant) = confirmation {
        let mut confirm = column![
            heading("Download and verify this quant?", 15),
            text(format!("{} · {}", variant.quant, variant.size())).size(13),
            text(variant.source.clone())
                .size(11)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            row![
                named_action_button(
                    confirm_id(&data.key),
                    standard_button_widget("Download and enable", Look::Primary, false),
                    Some(on(CardMessage::Confirm(variant.id.clone()))),
                ),
                named_action_button(
                    cancel_id(&data.key),
                    standard_button_widget("Cancel", Look::Command, false),
                    Some(on(CardMessage::Cancel)),
                ),
            ]
            .spacing(8)
            .wrap(),
        ]
        .spacing(8);
        confirm = confirm.width(Fill);
        body = body.push(
            container(confirm)
                .width(Fill)
                .padding(10)
                .style(confirmation_style),
        );
    }

    container(body)
        .width(Fill)
        .padding(15)
        .style(card_style)
        .into()
}
