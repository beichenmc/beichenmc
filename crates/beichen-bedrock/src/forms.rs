//! Bedrock Edition UI Form builders (`ModalFormRequest` `0x64` / `ModalFormResponse` `0x65`).
//!
//! Serializes exact Bedrock JSON for:
//! - [`SimpleForm`] (`"type": "form"`) — title, content, list of buttons (with optional icon)
//! - [`ModalForm`] (`"type": "modal"`) — title, content, two confirmation buttons
//! - [`CustomForm`] (`"type": "custom_form"`) — title + list of inputs (`label`, `input`, `toggle`,
//!   `slider`, `step_slider`, `dropdown`)
//!
//! Plus [`FormResponse`] to parse the JSON string returned in `ModalFormResponse`.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::proto::batch::RawBedrockPacket;

/// Button image icon for [`SimpleFormButton`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormImage {
    /// `"path"` (resource pack texture path) or `"url"`.
    #[serde(rename = "type")]
    pub kind: String,
    pub data: String,
}

impl FormImage {
    pub fn path(texture_path: impl Into<String>) -> Self {
        Self {
            kind: "path".to_string(),
            data: texture_path.into(),
        }
    }

    pub fn url(url: impl Into<String>) -> Self {
        Self {
            kind: "url".to_string(),
            data: url.into(),
        }
    }
}

/// One button inside a [`SimpleForm`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimpleFormButton {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<FormImage>,
}

/// Bedrock Simple Form (`"type": "form"`). Response JSON is `null` (closed) or `usize` button index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleForm {
    pub title: String,
    pub content: String,
    pub buttons: Vec<SimpleFormButton>,
}

impl SimpleForm {
    pub fn new(title: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            content: content.into(),
            buttons: Vec::new(),
        }
    }

    pub fn button(mut self, text: impl Into<String>) -> Self {
        self.buttons.push(SimpleFormButton {
            text: text.into(),
            image: None,
        });
        self
    }

    pub fn button_with_image(mut self, text: impl Into<String>, image: FormImage) -> Self {
        self.buttons.push(SimpleFormButton {
            text: text.into(),
            image: Some(image),
        });
        self
    }

    pub fn to_json(&self) -> String {
        serde_json::json!({
            "type": "form",
            "title": self.title,
            "content": self.content,
            "buttons": self.buttons,
        })
        .to_string()
    }
}

/// Build a [`SimpleForm`] from `(label, optional_icon)` pairs as a touch-friendly menu
/// alternative to fake chest GUIs. Icons beginning with `http://` or `https://` use
/// [`FormImage::url`]; all other icon strings use [`FormImage::path`].
pub fn simple_form_from_entries(
    title: impl Into<String>,
    content: impl Into<String>,
    entries: &[(&str, Option<&str>)],
) -> SimpleForm {
    let mut form = SimpleForm::new(title, content);
    for &(label, icon) in entries {
        form = match icon {
            Some(path) if path.starts_with("http://") || path.starts_with("https://") => {
                form.button_with_image(label, FormImage::url(path))
            }
            Some(path) => form.button_with_image(label, FormImage::path(path)),
            None => form.button(label),
        };
    }
    form
}

/// Encode a `ClientBoundCloseForm` (`0x136` / `310`) packet to clear all open forms on the client.
pub fn encode_close_form() -> RawBedrockPacket {
    crate::proto::world_ui::encode_clientbound_close_form()
}

/// Bedrock Modal Confirmation Form (`"type": "modal"`). Response JSON is `null` or `bool` (`true` = button1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModalForm {
    pub title: String,
    pub content: String,
    pub button1: String,
    pub button2: String,
}

impl ModalForm {
    pub fn new(
        title: impl Into<String>,
        content: impl Into<String>,
        button1: impl Into<String>,
        button2: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            content: content.into(),
            button1: button1.into(),
            button2: button2.into(),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::json!({
            "type": "modal",
            "title": self.title,
            "content": self.content,
            "button1": self.button1,
            "button2": self.button2,
        })
        .to_string()
    }
}

/// One element inside a [`CustomForm`].
#[derive(Debug, Clone, PartialEq)]
pub enum CustomFormElement {
    Label {
        text: String,
    },
    Input {
        text: String,
        placeholder: String,
        default: String,
    },
    Toggle {
        text: String,
        default: bool,
    },
    Slider {
        text: String,
        min: f32,
        max: f32,
        step: f32,
        default: f32,
    },
    StepSlider {
        text: String,
        steps: Vec<String>,
        default: usize,
    },
    Dropdown {
        text: String,
        options: Vec<String>,
        default: usize,
    },
}

impl CustomFormElement {
    fn to_value(&self) -> Value {
        match self {
            Self::Label { text } => serde_json::json!({
                "type": "label",
                "text": text,
            }),
            Self::Input {
                text,
                placeholder,
                default,
            } => serde_json::json!({
                "type": "input",
                "text": text,
                "placeholder": placeholder,
                "default": default,
            }),
            Self::Toggle { text, default } => serde_json::json!({
                "type": "toggle",
                "text": text,
                "default": default,
            }),
            Self::Slider {
                text,
                min,
                max,
                step,
                default,
            } => serde_json::json!({
                "type": "slider",
                "text": text,
                "min": min,
                "max": max,
                "step": step,
                "default": default,
            }),
            Self::StepSlider {
                text,
                steps,
                default,
            } => serde_json::json!({
                "type": "step_slider",
                "text": text,
                "steps": steps,
                "default": default,
            }),
            Self::Dropdown {
                text,
                options,
                default,
            } => serde_json::json!({
                "type": "dropdown",
                "text": text,
                "options": options,
                "default": default,
            }),
        }
    }
}

/// Bedrock Custom Form (`"type": "custom_form"`). Response JSON is `null` or a JSON array of element values.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomForm {
    pub title: String,
    pub content: Vec<CustomFormElement>,
}

impl CustomForm {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            content: Vec::new(),
        }
    }

    pub fn label(mut self, text: impl Into<String>) -> Self {
        self.content
            .push(CustomFormElement::Label { text: text.into() });
        self
    }

    pub fn input(
        mut self,
        text: impl Into<String>,
        placeholder: impl Into<String>,
        default: impl Into<String>,
    ) -> Self {
        self.content.push(CustomFormElement::Input {
            text: text.into(),
            placeholder: placeholder.into(),
            default: default.into(),
        });
        self
    }

    pub fn toggle(mut self, text: impl Into<String>, default: bool) -> Self {
        self.content.push(CustomFormElement::Toggle {
            text: text.into(),
            default,
        });
        self
    }

    pub fn slider(
        mut self,
        text: impl Into<String>,
        min: f32,
        max: f32,
        step: f32,
        default: f32,
    ) -> Self {
        self.content.push(CustomFormElement::Slider {
            text: text.into(),
            min,
            max,
            step,
            default,
        });
        self
    }

    pub fn step_slider(
        mut self,
        text: impl Into<String>,
        steps: Vec<String>,
        default: usize,
    ) -> Self {
        self.content.push(CustomFormElement::StepSlider {
            text: text.into(),
            steps,
            default,
        });
        self
    }

    pub fn dropdown(
        mut self,
        text: impl Into<String>,
        options: Vec<String>,
        default: usize,
    ) -> Self {
        self.content.push(CustomFormElement::Dropdown {
            text: text.into(),
            options,
            default,
        });
        self
    }

    pub fn to_json(&self) -> String {
        let elems: Vec<Value> = self.content.iter().map(CustomFormElement::to_value).collect();
        serde_json::json!({
            "type": "custom_form",
            "title": self.title,
            "content": elems,
        })
        .to_string()
    }
}

/// Parsed response from a Bedrock `ModalFormResponse` (`0x65`) JSON payload.
#[derive(Debug, Clone, PartialEq)]
pub enum FormResponse {
    /// Player dismissed/closed the form (`null` or missing response).
    Closed,
    /// [`SimpleForm`] button index clicked (`0..buttons.len()`).
    Simple(usize),
    /// [`ModalForm`] choice (`true` = `button1`, `false` = `button2`).
    Modal(bool),
    /// [`CustomForm`] element values in order (labels appear as `Value::Null`).
    Custom(Vec<Value>),
}

impl FormResponse {
    /// Parse a raw `ModalFormResponse` JSON string (or `None` when closed).
    pub fn parse(response_json: Option<&str>) -> Result<Self> {
        let Some(raw) = response_json else {
            return Ok(Self::Closed);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "null" {
            return Ok(Self::Closed);
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| anyhow!("invalid ModalFormResponse JSON: {e}"))?;
        match val {
            Value::Null => Ok(Self::Closed),
            Value::Bool(b) => Ok(Self::Modal(b)),
            Value::Number(n) => {
                let idx = n
                    .as_u64()
                    .ok_or_else(|| anyhow!("negative or non-integer SimpleForm button index"))?;
                Ok(Self::Simple(idx as usize))
            }
            Value::Array(arr) => Ok(Self::Custom(arr)),
            other => Err(anyhow!("unexpected ModalFormResponse JSON value: {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_all_form_types_and_parses_responses() {
        let sf = SimpleForm::new("Menu", "Pick one")
            .button("Play")
            .button_with_image("Shop", FormImage::path("textures/items/emerald"));
        let sf_v: Value = serde_json::from_str(&sf.to_json()).unwrap();
        assert_eq!(sf_v["type"], "form");
        assert_eq!(sf_v["buttons"][1]["image"]["type"], "path");
        assert_eq!(FormResponse::parse(Some("1")).unwrap(), FormResponse::Simple(1));
        assert_eq!(FormResponse::parse(Some("null")).unwrap(), FormResponse::Closed);
        assert_eq!(FormResponse::parse(None).unwrap(), FormResponse::Closed);

        let mf = ModalForm::new("Confirm", "Are you sure?", "Yes", "No");
        let mf_v: Value = serde_json::from_str(&mf.to_json()).unwrap();
        assert_eq!(mf_v["type"], "modal");
        assert_eq!(mf_v["button1"], "Yes");
        assert_eq!(FormResponse::parse(Some("true")).unwrap(), FormResponse::Modal(true));

        let cf = CustomForm::new("Settings")
            .label("Configure match")
            .input("Seed", "optional", "")
            .toggle("PvP", true)
            .slider("Border", 100.0, 2000.0, 100.0, 1000.0)
            .step_slider("Mode", vec!["Solo".into(), "Teams".into()], 0)
            .dropdown("Region", vec!["NA".into(), "EU".into()], 1);
        let cf_v: Value = serde_json::from_str(&cf.to_json()).unwrap();
        assert_eq!(cf_v["type"], "custom_form");
        assert_eq!(cf_v["content"].as_array().unwrap().len(), 6);
        assert_eq!(cf_v["content"][5]["type"], "dropdown");

        let parsed = FormResponse::parse(Some(r#"[null,"abc",true,1000,0,1]"#)).unwrap();
        match parsed {
            FormResponse::Custom(v) => {
                assert_eq!(v.len(), 6);
                assert_eq!(v[1], "abc");
                assert_eq!(v[2], true);
            }
            _ => panic!("expected Custom response"),
        }
    }

    #[test]
    fn builds_simple_form_from_entries_and_encodes_close_form() {
        let form = simple_form_from_entries(
            "Kit Menu",
            "Select a kit",
            &[
                ("Warrior", Some("textures/items/iron_sword")),
                ("Archer", None),
                ("WebIcon", Some("https://example.invalid/icon.png")),
            ],
        );
        assert_eq!(form.buttons.len(), 3);
        assert_eq!(
            form.buttons[0].image,
            Some(FormImage::path("textures/items/iron_sword"))
        );
        assert_eq!(form.buttons[1].image, None);
        assert_eq!(
            form.buttons[2].image,
            Some(FormImage::url("https://example.invalid/icon.png"))
        );

        let close_pkt = encode_close_form();
        assert_eq!(close_pkt.id, crate::proto::packets::PKT_CLIENTBOUND_CLOSE_FORM);
        assert!(close_pkt.body.is_empty());
    }
}
