//! Native `dialogs.wit` (`mc_protocol::dialog::Dialog`) ↔ Bedrock Forms bridge.
//!
//! Deterministically translates Java 26.3 inline dialogs (`Notice`,
//! `Confirmation`, `MultiAction`, `ServerLinks`, `DialogList`, and all four
//! `InputControl` variants: `Boolean`, `Text`, `SingleOption`, `NumberRange`)
//! into Bedrock Form JSON (`form`, `modal`, or `custom_form`), tracks per-player
//! pending form correlation state, and parses `ModalFormResponse` JSON back into
//! the exact same `CustomClick` / `DialogResponse` payload or command action.

use std::sync::{LazyLock, Mutex};

use mc_nbt::{Compound, Tag};
use mc_protocol::dialog::{
    ActionButton, CommonDialogData, Dialog, DialogAction, DialogBody, DialogHolder,
    DialogHolderSet, DialogInput, InputControl,
};
use rustc_hash::FxHashMap;
use serde_json::{json, Value};
use uuid::Uuid;

/// Rendered Bedrock Form JSON paired with its server-side correlation state.
#[derive(Debug, Clone)]
pub struct BedrockFormSpec {
    /// Serialized Bedrock Form JSON ready for `ModalFormRequest`.
    pub form_json: String,
    /// Pending correlation record stored until `ModalFormResponse` arrives.
    pub pending: PendingBedrockForm,
}

/// One input control tracked for a `custom_form` response.
#[derive(Debug, Clone)]
pub enum PendingCustomInput {
    Toggle {
        key: String,
        on_true: String,
        on_false: String,
    },
    Text {
        key: String,
    },
    SingleOption {
        key: String,
        option_ids: Vec<String>,
    },
    NumberRange {
        key: String,
    },
}

/// Server-side correlation state for an active Bedrock Form.
#[derive(Debug, Clone)]
pub enum PendingBedrockForm {
    SimpleForm {
        buttons: Vec<Option<DialogAction>>,
    },
    Modal {
        button1: Option<DialogAction>,
        button2: Option<DialogAction>,
    },
    CustomForm {
        /// Leading `"label"` elements in `content` that return `null` in the response array.
        label_offset: usize,
        inputs: Vec<PendingCustomInput>,
        /// Primary submit action when there is no action-selector dropdown.
        submit_action: Option<DialogAction>,
        /// When multiple action buttons existed on an input dialog, a trailing
        /// `"dropdown"` lets the Bedrock player pick which action to submit.
        button_actions: Vec<Option<DialogAction>>,
    },
}

/// Target dialog carried by [`BedrockFormOutcome::ShowDialog`].
#[derive(Debug, Clone)]
pub enum BedrockDialogTarget {
    /// Registry dialog identifier (e.g. `"minecraft:custom_options"`).
    Id(String),
    /// Inline nested dialog ready to render directly as a follow-up Bedrock form.
    Inline(Box<Dialog>),
}

impl PartialEq for BedrockDialogTarget {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Id(a), Self::Id(b)) => a == b,
            (Self::Inline(a), Self::Inline(b)) => a.to_tag() == b.to_tag(),
            _ => false,
        }
    }
}

/// Decoded server-side outcome of a Bedrock `ModalFormResponse`.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockFormOutcome {
    /// Player dismissed / closed the form (`null` or `None`).
    Dismissed,
    /// Button had no action attached.
    NoOp,
    /// Dispatches through the exact same `on_custom_click` → `dialog-response` path as Java.
    CustomClick {
        id: String,
        payload: Option<Compound>,
    },
    /// Runs a command as the player (`minecraft:run_command` / `minecraft:dynamic/run_command`).
    RunCommand(String),
    /// Advisory fallback for URL actions.
    OpenUrl(String),
    /// Advisory fallback for suggest-command actions.
    SuggestCommand(String),
    /// Advisory fallback for copy-to-clipboard actions.
    CopyToClipboard(String),
    /// Open a follow-up dialog (`minecraft:show_dialog` or inline `DialogList` selection).
    ShowDialog(BedrockDialogTarget),
    /// Advisory fallback for book page transitions (`minecraft:change_page`).
    ChangePage(i32),
}

fn body_text(common: &CommonDialogData) -> String {
    let mut parts = Vec::new();
    for b in &common.body {
        match b {
            DialogBody::PlainMessage { contents, .. } => {
                let s = contents.to_plain();
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            DialogBody::Item { description, .. } => {
                if let Some(desc) = description {
                    let s = desc.contents.to_plain();
                    if !s.is_empty() {
                        parts.push(s);
                    }
                }
            }
        }
    }
    parts.join("\n")
}

fn button_label(btn: &ActionButton) -> String {
    let s = btn.button.label.to_plain();
    if s.is_empty() {
        "OK".into()
    } else {
        s
    }
}

fn build_custom_form(
    common: &CommonDialogData,
    buttons: Vec<(String, Option<DialogAction>)>,
) -> BedrockFormSpec {
    let title = common.title.to_plain();
    let body = body_text(common);
    let mut content: Vec<Value> = Vec::new();
    let mut label_offset = 0usize;
    if !body.is_empty() {
        content.push(json!({
            "type": "label",
            "text": body,
        }));
        label_offset = 1;
    }

    let mut pending_inputs = Vec::with_capacity(common.inputs.len());
    for input in &common.inputs {
        push_custom_input(input, &mut content, &mut pending_inputs);
    }

    let (submit_action, button_actions) = if buttons.len() > 1 {
        let labels: Vec<String> = buttons.iter().map(|(l, _)| l.clone()).collect();
        content.push(json!({
            "type": "dropdown",
            "text": "Action",
            "options": labels,
            "default": 0,
        }));
        (None, buttons.into_iter().map(|(_, a)| a).collect())
    } else {
        let single = buttons.into_iter().next().and_then(|(_, a)| a);
        (single, Vec::new())
    };

    let form = json!({
        "type": "custom_form",
        "title": title,
        "content": content,
    });
    BedrockFormSpec {
        form_json: form.to_string(),
        pending: PendingBedrockForm::CustomForm {
            label_offset,
            inputs: pending_inputs,
            submit_action,
            button_actions,
        },
    }
}

fn push_custom_input(
    input: &DialogInput,
    content: &mut Vec<Value>,
    pending: &mut Vec<PendingCustomInput>,
) {
    match &input.control {
        InputControl::Boolean {
            label,
            initial,
            on_true,
            on_false,
        } => {
            content.push(json!({
                "type": "toggle",
                "text": label.to_plain(),
                "default": initial,
            }));
            pending.push(PendingCustomInput::Toggle {
                key: input.key.clone(),
                on_true: on_true.clone(),
                on_false: on_false.clone(),
            });
        }
        InputControl::Text {
            label,
            initial,
            ..
        } => {
            content.push(json!({
                "type": "input",
                "text": label.to_plain(),
                "placeholder": "",
                "default": initial,
            }));
            pending.push(PendingCustomInput::Text {
                key: input.key.clone(),
            });
        }
        InputControl::SingleOption {
            options,
            label,
            ..
        } => {
            let mut labels = Vec::with_capacity(options.len());
            let mut ids = Vec::with_capacity(options.len());
            let mut default_idx = 0usize;
            for (idx, opt) in options.iter().enumerate() {
                if opt.initial {
                    default_idx = idx;
                }
                let shown = opt
                    .display
                    .as_ref()
                    .map(|t| t.to_plain())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| opt.id.clone());
                labels.push(shown);
                ids.push(opt.id.clone());
            }
            content.push(json!({
                "type": "dropdown",
                "text": label.to_plain(),
                "options": labels,
                "default": default_idx,
            }));
            pending.push(PendingCustomInput::SingleOption {
                key: input.key.clone(),
                option_ids: ids,
            });
        }
        InputControl::NumberRange {
            label,
            start,
            end,
            initial,
            step,
            ..
        } => {
            let min = *start;
            let max = (*end).max(min);
            let step_val = step.unwrap_or(1.0).max(0.01);
            let default_val = initial.unwrap_or(min).clamp(min, max);
            content.push(json!({
                "type": "slider",
                "text": label.to_plain(),
                "min": min,
                "max": max,
                "step": step_val,
                "default": default_val,
            }));
            pending.push(PendingCustomInput::NumberRange {
                key: input.key.clone(),
            });
        }
    }
}

/// Convert any [`mc_protocol::dialog::Dialog`] deterministically into a Bedrock
/// Form JSON (`form` / `modal` / `custom_form`) + server-side correlation state.
pub fn dialog_to_bedrock_form(dialog: &Dialog) -> BedrockFormSpec {
    match dialog {
        Dialog::Notice { common, action } => {
            if !common.inputs.is_empty() {
                let btns = match action {
                    Some(a) => vec![(button_label(a), a.action.clone())],
                    None => vec![("OK".into(), None)],
                };
                return build_custom_form(common, btns);
            }
            let (label, act) = match action {
                Some(a) => (button_label(a), a.action.clone()),
                None => ("OK".into(), None),
            };
            let form = json!({
                "type": "form",
                "title": common.title.to_plain(),
                "content": body_text(common),
                "buttons": [{ "text": label }],
            });
            BedrockFormSpec {
                form_json: form.to_string(),
                pending: PendingBedrockForm::SimpleForm { buttons: vec![act] },
            }
        }

        Dialog::Confirmation { common, yes, no } => {
            if !common.inputs.is_empty() {
                let btns = vec![
                    (button_label(yes), yes.action.clone()),
                    (button_label(no), no.action.clone()),
                ];
                return build_custom_form(common, btns);
            }
            let form = json!({
                "type": "modal",
                "title": common.title.to_plain(),
                "content": body_text(common),
                "button1": button_label(yes),
                "button2": button_label(no),
            });
            BedrockFormSpec {
                form_json: form.to_string(),
                pending: PendingBedrockForm::Modal {
                    button1: yes.action.clone(),
                    button2: no.action.clone(),
                },
            }
        }

        Dialog::MultiAction {
            common,
            actions,
            exit_action,
            ..
        } => {
            let mut all_buttons: Vec<(String, Option<DialogAction>)> = actions
                .iter()
                .map(|a| (button_label(a), a.action.clone()))
                .collect();
            if let Some(exit) = exit_action {
                all_buttons.push((button_label(exit), exit.action.clone()));
            }
            if !common.inputs.is_empty() {
                return build_custom_form(common, all_buttons);
            }
            let json_buttons: Vec<Value> = all_buttons
                .iter()
                .map(|(l, _)| json!({ "text": l }))
                .collect();
            let form = json!({
                "type": "form",
                "title": common.title.to_plain(),
                "content": body_text(common),
                "buttons": json_buttons,
            });
            BedrockFormSpec {
                form_json: form.to_string(),
                pending: PendingBedrockForm::SimpleForm {
                    buttons: all_buttons.into_iter().map(|(_, a)| a).collect(),
                },
            }
        }

        Dialog::ServerLinks {
            common,
            exit_action,
            ..
        } => {
            let mut all_buttons: Vec<(String, Option<DialogAction>)> = Vec::new();
            if let Some(exit) = exit_action {
                all_buttons.push((button_label(exit), exit.action.clone()));
            } else {
                all_buttons.push(("Close".into(), None));
            }
            if !common.inputs.is_empty() {
                return build_custom_form(common, all_buttons);
            }
            let json_buttons: Vec<Value> = all_buttons
                .iter()
                .map(|(l, _)| json!({ "text": l }))
                .collect();
            let form = json!({
                "type": "form",
                "title": common.title.to_plain(),
                "content": body_text(common),
                "buttons": json_buttons,
            });
            BedrockFormSpec {
                form_json: form.to_string(),
                pending: PendingBedrockForm::SimpleForm {
                    buttons: all_buttons.into_iter().map(|(_, a)| a).collect(),
                },
            }
        }

        Dialog::DialogList {
            common,
            dialogs,
            exit_action,
            ..
        } => {
            let mut all_buttons: Vec<(String, Option<DialogAction>)> = Vec::new();
            match dialogs {
                DialogHolderSet::TagPath(tag) => {
                    all_buttons.push((
                        format!("#{tag}"),
                        Some(DialogAction::Custom {
                            id: tag.clone(),
                            payload: None,
                        }),
                    ));
                }
                DialogHolderSet::Ids(ids) => {
                    for id in ids {
                        all_buttons.push((
                            id.to_string(),
                            Some(DialogAction::Custom {
                                id: id.clone(),
                                payload: None,
                            }),
                        ));
                    }
                }
                DialogHolderSet::Inline(list) => {
                    for (idx, d) in list.iter().enumerate() {
                        let lbl = match d {
                            Dialog::Notice { common, .. }
                            | Dialog::Confirmation { common, .. }
                            | Dialog::MultiAction { common, .. }
                            | Dialog::ServerLinks { common, .. }
                            | Dialog::DialogList { common, .. } => {
                                let t = common.title.to_plain();
                                if t.is_empty() {
                                    format!("Dialog {}", idx + 1)
                                } else {
                                    t
                                }
                            }
                        };
                        all_buttons.push((
                            lbl,
                            Some(DialogAction::ShowDialog(DialogHolder::Inline(Box::new(
                                d.clone(),
                            )))),
                        ));
                    }
                }
            }
            if let Some(exit) = exit_action {
                all_buttons.push((button_label(exit), exit.action.clone()));
            }
            if !common.inputs.is_empty() {
                return build_custom_form(common, all_buttons);
            }
            let json_buttons: Vec<Value> = all_buttons
                .iter()
                .map(|(l, _)| json!({ "text": l }))
                .collect();
            let form = json!({
                "type": "form",
                "title": common.title.to_plain(),
                "content": body_text(common),
                "buttons": json_buttons,
            });
            BedrockFormSpec {
                form_json: form.to_string(),
                pending: PendingBedrockForm::SimpleForm {
                    buttons: all_buttons.into_iter().map(|(_, a)| a).collect(),
                },
            }
        }
    }
}

/// Parse a Bedrock `ModalFormResponse` JSON string against its correlated
/// [`PendingBedrockForm`] and produce the equivalent server-side action.
pub fn parse_form_response(
    pending: &PendingBedrockForm,
    response_json: Option<&str>,
) -> BedrockFormOutcome {
    let Some(raw) = response_json.map(str::trim) else {
        return BedrockFormOutcome::Dismissed;
    };
    if raw.is_empty() || raw == "null" {
        return BedrockFormOutcome::Dismissed;
    }
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return BedrockFormOutcome::Dismissed;
    };
    if val.is_null() {
        return BedrockFormOutcome::Dismissed;
    }

    match pending {
        PendingBedrockForm::SimpleForm { buttons } => {
            let Some(idx) = val.as_u64().map(|n| n as usize) else {
                return BedrockFormOutcome::Dismissed;
            };
            let action = buttons.get(idx).and_then(|a| a.as_ref());
            resolve_action(action, None)
        }
        PendingBedrockForm::Modal { button1, button2 } => {
            let Some(clicked_first) = val.as_bool() else {
                return BedrockFormOutcome::Dismissed;
            };
            let action = if clicked_first {
                button1.as_ref()
            } else {
                button2.as_ref()
            };
            resolve_action(action, None)
        }
        PendingBedrockForm::CustomForm {
            label_offset,
            inputs,
            submit_action,
            button_actions,
        } => {
            let Some(arr) = val.as_array() else {
                return BedrockFormOutcome::Dismissed;
            };
            let mut compound = Compound::new();
            let mut string_map: Vec<(String, String)> = Vec::with_capacity(inputs.len());
            for (i, inp) in inputs.iter().enumerate() {
                let elem = arr.get(label_offset + i);
                match inp {
                    PendingCustomInput::Toggle {
                        key,
                        on_true,
                        on_false,
                    } => {
                        let b = elem.and_then(Value::as_bool).unwrap_or(false);
                        let v = if b { on_true } else { on_false }.clone();
                        compound.insert(key.clone(), Tag::String(v.clone()));
                        string_map.push((key.clone(), v));
                    }
                    PendingCustomInput::Text { key } => {
                        let s = elem.and_then(Value::as_str).unwrap_or("").to_string();
                        compound.insert(key.clone(), Tag::String(s.clone()));
                        string_map.push((key.clone(), s));
                    }
                    PendingCustomInput::SingleOption { key, option_ids } => {
                        let idx = elem.and_then(Value::as_u64).unwrap_or(0) as usize;
                        let chosen = option_ids
                            .get(idx)
                            .cloned()
                            .unwrap_or_default();
                        compound.insert(key.clone(), Tag::String(chosen.clone()));
                        string_map.push((key.clone(), chosen));
                    }
                    PendingCustomInput::NumberRange { key } => {
                        let n = elem.and_then(Value::as_f64).unwrap_or(0.0) as f32;
                        compound.insert(key.clone(), Tag::Float(n));
                        string_map.push((key.clone(), n.to_string()));
                    }
                }
            }
            let chosen_action = if !button_actions.is_empty() {
                let idx = arr
                    .get(label_offset + inputs.len())
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                button_actions.get(idx).and_then(|a| a.as_ref())
            } else {
                submit_action.as_ref()
            };
            resolve_action(chosen_action, Some((compound, &string_map)))
        }
    }
}

fn resolve_action(
    action: Option<&DialogAction>,
    inputs: Option<(Compound, &[(String, String)])>,
) -> BedrockFormOutcome {
    let Some(action) = action else {
        return BedrockFormOutcome::NoOp;
    };
    match action {
        DialogAction::Custom { id, payload } => {
            let merged = match (payload, inputs) {
                (Some(Tag::Compound(c)), Some((inp, _))) => {
                    let mut out = c.clone();
                    for (k, v) in inp.iter() {
                        out.insert(k.to_string(), v.clone());
                    }
                    Some(out)
                }
                (Some(Tag::Compound(c)), None) => Some(c.clone()),
                (Some(other), Some((inp, _))) => {
                    let mut out = Compound::new();
                    out.insert("payload".to_string(), other.clone());
                    for (k, v) in inp.iter() {
                        out.insert(k.to_string(), v.clone());
                    }
                    Some(out)
                }
                (Some(other), None) => {
                    let mut out = Compound::new();
                    out.insert("payload".to_string(), other.clone());
                    Some(out)
                }
                (None, Some((inp, _))) => Some(inp),
                (None, None) => None,
            };
            BedrockFormOutcome::CustomClick {
                id: id.to_string(),
                payload: merged,
            }
        }
        DialogAction::DynamicCustom { id, additions } => {
            let mut merged = additions.clone().unwrap_or_else(Compound::new);
            if let Some((inp, _)) = inputs {
                for (k, v) in inp.iter() {
                    merged.insert(k.to_string(), v.clone());
                }
            }
            BedrockFormOutcome::CustomClick {
                id: id.to_string(),
                payload: Some(merged),
            }
        }
        DialogAction::RunCommand(cmd) => BedrockFormOutcome::RunCommand(cmd.clone()),
        DialogAction::DynamicRunCommand(template) => {
            let mut expanded = template.clone();
            if let Some((_, pairs)) = inputs {
                for (k, v) in pairs {
                    expanded = expanded.replace(&format!("$({k})"), v);
                }
            }
            BedrockFormOutcome::RunCommand(expanded)
        }
        DialogAction::OpenUrl(url) => BedrockFormOutcome::OpenUrl(url.clone()),
        DialogAction::SuggestCommand(cmd) => BedrockFormOutcome::SuggestCommand(cmd.clone()),
        DialogAction::CopyToClipboard(v) => BedrockFormOutcome::CopyToClipboard(v.clone()),
        DialogAction::ChangePage(page) => BedrockFormOutcome::ChangePage(*page),
        DialogAction::ShowDialog(holder) => match holder {
            DialogHolder::Id(id) => {
                BedrockFormOutcome::ShowDialog(BedrockDialogTarget::Id(id.to_string()))
            }
            DialogHolder::Inline(dialog) => {
                BedrockFormOutcome::ShowDialog(BedrockDialogTarget::Inline(dialog.clone()))
            }
        },
    }
}

/// Per-player pending Bedrock Form correlation store.
#[derive(Debug, Default)]
pub struct BedrockFormStore {
    next_id: u32,
    pending: FxHashMap<(Uuid, u32), PendingBedrockForm>,
}

impl BedrockFormStore {
    pub fn register(&mut self, player: Uuid, form: PendingBedrockForm) -> u32 {
        // Evict any superseded pending forms for this player so stale entries never accumulate.
        self.clear_player(player);
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = self.next_id;
        self.pending.insert((player, id), form);
        id
    }

    pub fn take(&mut self, player: Uuid, form_id: u32) -> Option<PendingBedrockForm> {
        self.pending.remove(&(player, form_id))
    }

    pub fn clear_player(&mut self, player: Uuid) {
        self.pending.retain(|(u, _), _| *u != player);
    }
}

static PENDING_FORMS: LazyLock<Mutex<BedrockFormStore>> =
    LazyLock::new(|| Mutex::new(BedrockFormStore::default()));

/// Register a pending Bedrock form for `player` and return its allocated `form_id`.
pub fn register_pending_form(player: Uuid, form: PendingBedrockForm) -> u32 {
    PENDING_FORMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .register(player, form)
}

/// Consume and parse a `ModalFormResponse` for `(player, form_id)`.
pub fn take_and_parse_form_response(
    player: Uuid,
    form_id: u32,
    response_json: Option<&str>,
) -> Option<BedrockFormOutcome> {
    let pending = PENDING_FORMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(player, form_id)?;
    Some(parse_form_response(&pending, response_json))
}

/// Remove all pending forms for `player` (on `clear_dialog` or disconnect).
pub fn clear_player_forms(player: Uuid) {
    PENDING_FORMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_player(player);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::dialog::{CommonButtonData, SingleOptionEntry};
    use mc_protocol::text::Text;
    use mc_protocol::Identifier;

    fn id(s: &str) -> Identifier {
        s.parse().expect("valid identifier")
    }

    #[test]
    fn notice_dialog_roundtrip() {
        let dialog = Dialog::Notice {
            common: CommonDialogData {
                title: Text::literal("Rules"),
                body: vec![DialogBody::PlainMessage {
                    contents: Text::literal("Play fair."),
                    width: 200,
                }],
                ..Default::default()
            },
            action: Some(ActionButton::new(
                Text::literal("Accept"),
                150,
                None,
                DialogAction::Custom {
                    id: id("beichen:rules_ok"),
                    payload: None,
                },
            )),
        };
        let spec = dialog_to_bedrock_form(&dialog);
        let v: Value = serde_json::from_str(&spec.form_json).unwrap();
        assert_eq!(v["type"], "form");
        assert_eq!(v["title"], "Rules");
        assert_eq!(v["content"], "Play fair.");
        assert_eq!(v["buttons"][0]["text"], "Accept");

        let out = parse_form_response(&spec.pending, Some("0"));
        assert_eq!(
            out,
            BedrockFormOutcome::CustomClick {
                id: "beichen:rules_ok".into(),
                payload: None,
            }
        );
        assert_eq!(
            parse_form_response(&spec.pending, None),
            BedrockFormOutcome::Dismissed
        );
    }

    #[test]
    fn confirmation_dialog_roundtrip() {
        let dialog = Dialog::Confirmation {
            common: CommonDialogData::titled(Text::literal("Confirm Reset")),
            yes: ActionButton::new(
                Text::literal("Yes"),
                150,
                None,
                DialogAction::Custom {
                    id: id("beichen:confirm_yes"),
                    payload: None,
                },
            ),
            no: ActionButton::new(
                Text::literal("No"),
                150,
                None,
                DialogAction::Custom {
                    id: id("beichen:confirm_no"),
                    payload: None,
                },
            ),
        };
        let spec = dialog_to_bedrock_form(&dialog);
        let v: Value = serde_json::from_str(&spec.form_json).unwrap();
        assert_eq!(v["type"], "modal");
        assert_eq!(v["button1"], "Yes");
        assert_eq!(v["button2"], "No");

        assert_eq!(
            parse_form_response(&spec.pending, Some("true")),
            BedrockFormOutcome::CustomClick {
                id: "beichen:confirm_yes".into(),
                payload: None,
            }
        );
        assert_eq!(
            parse_form_response(&spec.pending, Some("false")),
            BedrockFormOutcome::CustomClick {
                id: "beichen:confirm_no".into(),
                payload: None,
            }
        );
    }

    #[test]
    fn multi_action_server_links_and_dialog_list_roundtrip() {
        let multi = Dialog::MultiAction {
            common: CommonDialogData::titled(Text::literal("Menu")),
            actions: vec![
                ActionButton::new(
                    Text::literal("Play"),
                    150,
                    None,
                    DialogAction::RunCommand("/join".into()),
                ),
                ActionButton::new(
                    Text::literal("Stats"),
                    150,
                    None,
                    DialogAction::Custom {
                        id: id("beichen:stats"),
                        payload: None,
                    },
                ),
            ],
            exit_action: Some(ActionButton {
                button: CommonButtonData::label(Text::literal("Exit")),
                action: None,
            }),
            columns: 2,
        };
        let spec = dialog_to_bedrock_form(&multi);
        assert_eq!(
            parse_form_response(&spec.pending, Some("0")),
            BedrockFormOutcome::RunCommand("/join".into())
        );
        assert_eq!(
            parse_form_response(&spec.pending, Some("1")),
            BedrockFormOutcome::CustomClick {
                id: "beichen:stats".into(),
                payload: None,
            }
        );
        assert_eq!(
            parse_form_response(&spec.pending, Some("2")),
            BedrockFormOutcome::NoOp
        );

        let links = Dialog::ServerLinks {
            common: CommonDialogData::titled(Text::literal("Links")),
            exit_action: None,
            columns: 2,
            button_width: 150,
        };
        let links_spec = dialog_to_bedrock_form(&links);
        let lv: Value = serde_json::from_str(&links_spec.form_json).unwrap();
        assert_eq!(lv["type"], "form");
        assert_eq!(
            parse_form_response(&links_spec.pending, Some("0")),
            BedrockFormOutcome::NoOp
        );

        let dlist = Dialog::DialogList {
            common: CommonDialogData::titled(Text::literal("Pick")),
            dialogs: DialogHolderSet::Ids(vec![id("beichen:kits"), id("beichen:scenarios")]),
            exit_action: None,
            columns: 2,
            button_width: 150,
        };
        let dspec = dialog_to_bedrock_form(&dlist);
        assert_eq!(
            parse_form_response(&dspec.pending, Some("1")),
            BedrockFormOutcome::CustomClick {
                id: "beichen:scenarios".into(),
                payload: None,
            }
        );
    }

    #[test]
    fn custom_form_all_four_input_types_roundtrip() {
        let dialog = Dialog::Notice {
            common: CommonDialogData {
                title: Text::literal("Match Setup"),
                body: vec![DialogBody::PlainMessage {
                    contents: Text::literal("Configure options"),
                    width: 200,
                }],
                inputs: vec![
                    DialogInput {
                        key: "pvp".into(),
                        control: InputControl::Boolean {
                            label: Text::literal("Enable PvP"),
                            initial: true,
                            on_true: "enabled".into(),
                            on_false: "disabled".into(),
                        },
                    },
                    DialogInput {
                        key: "arena".into(),
                        control: InputControl::text(Text::literal("Arena Name"), 32),
                    },
                    DialogInput {
                        key: "mode".into(),
                        control: InputControl::single_option(
                            Text::literal("Mode"),
                            vec![
                                SingleOptionEntry {
                                    id: "ffa".into(),
                                    display: Some(Text::literal("Free For All")),
                                    initial: false,
                                },
                                SingleOptionEntry {
                                    id: "to2".into(),
                                    display: Some(Text::literal("Teams of 2")),
                                    initial: true,
                                },
                            ],
                        ),
                    },
                    DialogInput {
                        key: "border".into(),
                        control: InputControl::number_range(
                            Text::literal("Border Radius"),
                            100.0,
                            2000.0,
                            1000.0,
                            50.0,
                        ),
                    },
                ],
                ..Default::default()
            },
            action: Some(ActionButton::new(
                Text::literal("Create"),
                150,
                None,
                DialogAction::DynamicCustom {
                    id: id("beichen:create_match"),
                    additions: None,
                },
            )),
        };

        let spec = dialog_to_bedrock_form(&dialog);
        let v: Value = serde_json::from_str(&spec.form_json).unwrap();
        assert_eq!(v["type"], "custom_form");
        let content = v["content"].as_array().unwrap();
        assert_eq!(content.len(), 5); // 1 label + 4 inputs
        assert_eq!(content[0]["type"], "label");
        assert_eq!(content[1]["type"], "toggle");
        assert_eq!(content[2]["type"], "input");
        assert_eq!(content[3]["type"], "dropdown");
        assert_eq!(content[3]["default"], 1);
        assert_eq!(content[4]["type"], "slider");

        // Bedrock submits [null (for label), true, "Nether", 1, 1500.0]
        let out = parse_form_response(
            &spec.pending,
            Some(r#"[null, true, "Nether", 1, 1500.0]"#),
        );
        match out {
            BedrockFormOutcome::CustomClick { id, payload } => {
                assert_eq!(id, "beichen:create_match");
                let c = payload.expect("payload compound");
                assert_eq!(c.get_str("pvp"), Some("enabled"));
                assert_eq!(c.get_str("arena"), Some("Nether"));
                assert_eq!(c.get_str("mode"), Some("to2"));
                assert_eq!(c.get_float("border"), Some(1500.0));
            }
            other => panic!("expected CustomClick, got {other:?}"),
        }
    }

    #[test]
    fn custom_action_merges_inputs_show_dialog_and_store_evicts_superseded() {
        // P2-12: DialogAction::Custom with a static compound payload MUST merge form inputs.
        let mut base = Compound::new();
        base.insert("action", Tag::String("buy".into()));
        let dialog = Dialog::Notice {
            common: CommonDialogData {
                title: Text::literal("Shop"),
                inputs: vec![DialogInput {
                    key: "amount".into(),
                    control: InputControl::text(Text::literal("Amount"), 8),
                }],
                ..Default::default()
            },
            action: Some(ActionButton::new(
                Text::literal("Confirm"),
                150,
                None,
                DialogAction::Custom {
                    id: id("beichen:shop_buy"),
                    payload: Some(Tag::Compound(base)),
                },
            )),
        };
        let spec = dialog_to_bedrock_form(&dialog);
        match parse_form_response(&spec.pending, Some(r#"["12"]"#)) {
            BedrockFormOutcome::CustomClick { id, payload } => {
                assert_eq!(id, "beichen:shop_buy");
                let c = payload.expect("merged payload");
                assert_eq!(c.get_str("action"), Some("buy"));
                assert_eq!(c.get_str("amount"), Some("12"));
            }
            other => panic!("expected CustomClick with merged inputs, got {other:?}"),
        }

        // P2-13: Inline DialogList items and ShowDialog/ChangePage produce real outcomes.
        let nested = Dialog::Notice {
            common: CommonDialogData::titled(Text::literal("Nested Page")),
            action: None,
        };
        let dlist = Dialog::DialogList {
            common: CommonDialogData::titled(Text::literal("Main Menu")),
            dialogs: DialogHolderSet::Inline(vec![nested.clone()]),
            exit_action: Some(ActionButton::new(
                Text::literal("Page 2"),
                150,
                None,
                DialogAction::ChangePage(2),
            )),
            columns: 1,
            button_width: 150,
        };
        let list_spec = dialog_to_bedrock_form(&dlist);
        assert_eq!(
            parse_form_response(&list_spec.pending, Some("0")),
            BedrockFormOutcome::ShowDialog(BedrockDialogTarget::Inline(Box::new(nested)))
        );
        assert_eq!(
            parse_form_response(&list_spec.pending, Some("1")),
            BedrockFormOutcome::ChangePage(2)
        );

        // P3: BedrockFormStore::register evicts superseded pending forms for the same player.
        let mut store = BedrockFormStore::default();
        let player = Uuid::new_v4();
        let id1 = store.register(player, spec.pending.clone());
        let id2 = store.register(player, list_spec.pending.clone());
        assert_ne!(id1, id2);
        assert!(store.take(player, id1).is_none(), "superseded form must be evicted");
        assert!(store.take(player, id2).is_some(), "latest form must remain retrievable");
    }
}
