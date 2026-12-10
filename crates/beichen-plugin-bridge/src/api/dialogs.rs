//! `dialogs` interface — Paper's `Dialog` API.
//!
//! The wire model is `mc_protocol::dialog::Dialog`
//! (`crates/protocol/src/dialog.rs`), sent as
//! `ClientboundShowDialogPacket(Inline(nbt))` — exactly what the compiled UHC
//! mode did through the shared dialog builder.
//!
//! This module maps the guest's declarative records onto that model field for
//! field; it does not touch the UHC mode's own dialog table.

use super::super::ctx::{ServerCtx, stack_from_bytes, uuid_by_any};
use super::Api;
use super::stack_to_nbt;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

use mc_protocol::dialog::Dialog;
use mc_protocol::dialog::{
    ActionButton, CommonButtonData, CommonDialogData, DialogAction, DialogAfterAction, DialogBody,
    DialogHolderSet, DialogInput, InputControl, PlainMessage, SingleOptionEntry,
};

/// `after-action` → the protocol enum.
fn after_action(a: wit::dialogs::AfterAction) -> DialogAfterAction {
    match a {
        wit::dialogs::AfterAction::Close => DialogAfterAction::Close,
        wit::dialogs::AfterAction::None => DialogAfterAction::None,
        wit::dialogs::AfterAction::WaitForResponse => DialogAfterAction::WaitForResponse,
    }
}

/// A resource key from the guest. An invalid key falls back to the plugin's
/// own namespace, as the click handler never matches it.
fn identifier(key: &str) -> mc_protocol::Identifier {
    key.parse()
        .unwrap_or_else(|_| mc_protocol::Identifier::new("beichenmc", "dialog"))
}

/// One guest input → a protocol `DialogInput`. An empty key is replaced by a
/// positional one, so two inputs in one dialog never collide.
fn input_of(
    memo: &mut rustc_hash::FxHashMap<String, mc_protocol::text::Text>,
    index: usize,
    i: &wit::dialogs::DialogInput,
) -> DialogInput {
    let positional = |key: &str| {
        if key.is_empty() {
            if index == 0 {
                "input".to_string()
            } else {
                format!("input{index}")
            }
        } else {
            key.to_string()
        }
    };
    match i {
        wit::dialogs::DialogInput::Toggle(t) => DialogInput {
            key: positional(&t.key),
            control: InputControl::Boolean {
                label: super::super::ctx::json_text_memo_in(memo, &t.label),
                initial: t.initial,
                on_true: t.on_true.clone(),
                on_false: t.on_false.clone(),
            },
        },
        wit::dialogs::DialogInput::Text(t) => DialogInput {
            key: positional(&t.key),
            control: InputControl::Text {
                width: t.width,
                label: super::super::ctx::json_text_memo_in(memo, &t.label),
                label_visible: t.label_visible,
                initial: t.initial.clone(),
                max_length: t.max_length,
                multiline: t.multiline,
            },
        },
        wit::dialogs::DialogInput::SingleOption(s) => DialogInput {
            key: positional(&s.key),
            control: InputControl::SingleOption {
                width: s.width,
                label: super::super::ctx::json_text_memo_in(memo, &s.label),
                label_visible: s.label_visible,
                options: s
                    .options
                    .iter()
                    .map(|e: &wit::dialogs::SingleOptionEntry| SingleOptionEntry {
                        id: e.id.clone(),
                        display: e
                            .display
                            .as_ref()
                            .map(|d| super::super::ctx::json_text_memo_in(memo, d)),
                        initial: e.initial,
                    })
                    .collect(),
            },
        },
        wit::dialogs::DialogInput::NumberRange(n) => DialogInput {
            key: positional(&n.key),
            control: InputControl::NumberRange {
                width: n.width,
                label: super::super::ctx::json_text_memo_in(memo, &n.label),
                label_format: n.label_format.clone(),
                start: n.start,
                end: n.end,
                initial: n.initial,
                step: n.step,
            },
        },
    }
}

/// A `plain-message` body paragraph.
fn plain_of(
    memo: &mut rustc_hash::FxHashMap<String, mc_protocol::text::Text>,
    p: &wit::dialogs::PlainMessage,
) -> PlainMessage {
    PlainMessage {
        contents: super::super::ctx::json_text_memo_in(memo, &p.contents),
        width: p.width,
    }
}

/// One body entry. An item body's stack becomes its `ItemStackTemplate`
/// compound (`{id, count, components}`, the chest-lock form `stack_to_nbt`
/// writes). `None` for a stack that does not decode.
fn body_of(
    memo: &mut rustc_hash::FxHashMap<String, mc_protocol::text::Text>,
    b: &wit::dialogs::DialogBody,
) -> Option<DialogBody> {
    Some(match b {
        wit::dialogs::DialogBody::Plain(p) => DialogBody::PlainMessage {
            contents: super::super::ctx::json_text_memo_in(memo, &p.contents),
            width: p.width,
        },
        wit::dialogs::DialogBody::Item(i) => DialogBody::Item {
            item: stack_to_nbt(&stack_from_bytes(&i.item)?),
            description: i.description.as_ref().map(|p| plain_of(memo, p)),
            show_decorations: i.show_decorations,
            show_tooltip: i.show_tooltip,
            width: i.width,
            height: i.height,
        },
    })
}

/// The guest's `dialog-action` → the protocol `DialogAction`.
fn action_of(a: &wit::dialogs::DialogAction) -> DialogAction {
    match a {
        wit::dialogs::DialogAction::Custom(id) => DialogAction::Custom {
            id: identifier(id),
            payload: None,
        },
        wit::dialogs::DialogAction::DynamicCustom(id) => DialogAction::DynamicCustom {
            id: identifier(id),
            additions: Some(mc_nbt::Compound::new()),
        },
        wit::dialogs::DialogAction::OpenUrl(url) => DialogAction::OpenUrl(url.clone()),
        wit::dialogs::DialogAction::RunCommand(cmd) => DialogAction::RunCommand(cmd.clone()),
        wit::dialogs::DialogAction::SuggestCommand(cmd) => {
            DialogAction::SuggestCommand(cmd.clone())
        }
        wit::dialogs::DialogAction::ChangePage(page) => DialogAction::ChangePage(*page),
        wit::dialogs::DialogAction::CopyToClipboard(value) => {
            DialogAction::CopyToClipboard(value.clone())
        }
        wit::dialogs::DialogAction::DynamicRunCommand(template) => {
            DialogAction::DynamicRunCommand(template.clone())
        }
    }
}

/// One action button: label, width, tooltip and the optional action.
fn button_of(
    memo: &mut rustc_hash::FxHashMap<String, mc_protocol::text::Text>,
    b: &wit::dialogs::DialogButton,
) -> ActionButton {
    ActionButton {
        button: CommonButtonData {
            label: super::super::ctx::json_text_memo_in(memo, &b.label),
            tooltip: b
                .tooltip
                .as_ref()
                .map(|t| super::super::ctx::json_text_memo_in(memo, t)),
            width: b.width,
        },
        action: b.action.as_ref().map(action_of),
    }
}

/// The fields every dialog shape carries (`CommonDialogData`).
fn common_of(
    memo: &mut rustc_hash::FxHashMap<String, mc_protocol::text::Text>,
    c: &wit::dialogs::DialogCommon,
) -> Option<CommonDialogData> {
    Some(CommonDialogData {
        title: super::super::ctx::json_text_memo_in(memo, &c.title),
        external_title: c
            .external_title
            .as_ref()
            .map(|t| super::super::ctx::json_text_memo_in(memo, t)),
        can_close_with_escape: c.can_close_with_escape,
        pause: c.pause,
        after_action: after_action(c.after_action),
        body: c
            .body
            .iter()
            .map(|b| body_of(memo, b))
            .collect::<Option<Vec<_>>>()?,
        inputs: c
            .inputs
            .iter()
            .enumerate()
            .map(|(i, x)| input_of(memo, i, x))
            .collect(),
    })
}

/// The guest's `dialog` variant → the protocol `Dialog`. `None` when a body
/// entry does not decode (nothing is shown).
fn dialog_of(
    memo: &mut rustc_hash::FxHashMap<String, mc_protocol::text::Text>,
    d: &wit::dialogs::Dialog,
) -> Option<Dialog> {
    Some(match d {
        wit::dialogs::Dialog::Notice(n) => Dialog::Notice {
            common: common_of(memo, &n.common)?,
            action: n.action.as_ref().map(|b| button_of(memo, b)),
        },
        wit::dialogs::Dialog::MultiAction(m) => Dialog::MultiAction {
            common: common_of(memo, &m.common)?,
            actions: m.buttons.iter().map(|b| button_of(memo, b)).collect(),
            exit_action: m.exit_action.as_ref().map(|b| button_of(memo, b)),
            columns: m.columns,
        },
        wit::dialogs::Dialog::Confirmation(c) => Dialog::Confirmation {
            common: common_of(memo, &c.common)?,
            yes: button_of(memo, &c.yes),
            no: button_of(memo, &c.no),
        },
        wit::dialogs::Dialog::ServerLinks(s) => Dialog::ServerLinks {
            common: common_of(memo, &s.common)?,
            exit_action: s.exit_action.as_ref().map(|b| button_of(memo, b)),
            columns: s.columns,
            button_width: s.button_width,
        },
        wit::dialogs::Dialog::DialogList(l) => Dialog::DialogList {
            common: common_of(memo, &l.common)?,
            dialogs: match &l.dialogs {
                wit::dialogs::DialogHolderSet::Tag(path) => {
                    DialogHolderSet::TagPath(identifier(path))
                }
                wit::dialogs::DialogHolderSet::Ids(ids) => {
                    DialogHolderSet::Ids(ids.iter().map(|id| identifier(id)).collect())
                }
            },
            exit_action: l.exit_action.as_ref().map(|b| button_of(memo, b)),
            columns: l.columns,
            button_width: l.button_width,
        },
    })
}

impl<'a> Api<'a> {
    /// `ServerPlayer.openDialog` — inline `ShowDialog` for Java, or native
    /// `ModalFormRequest` JSON for Bedrock players.
    pub fn show_dialog(&mut self, uuid: uuid::Uuid, dialog: &Dialog) {
        if let Some(eid) = self.eid(uuid)
            && let Some(p) = self.server.players().players.get(&eid)
            && p.conn.is_bedrock()
        {
            let spec = crate::bedrock_forms::dialog_to_bedrock_form(dialog);
            let form_id = crate::bedrock_forms::register_pending_form(uuid, spec.pending);
            p.conn.send_bedrock(beichen_net::BedrockOutboundEvent::ModalFormRequest {
                form_id,
                form_json: spec.form_json,
            });
            return;
        }
        let mc_nbt::Tag::Compound(c) = dialog.to_tag() else {
            return;
        };
        self.send_to(
            uuid,
            mc_protocol::packets::play_clientbound_ui::ShowDialog::ID,
            &mc_protocol::packets::play_clientbound_ui::ShowDialog::Inline(c),
        );
    }

    /// `ClientboundClearDialogPacket` (or `CloseForms` for Bedrock players).
    pub fn clear_dialog(&mut self, uuid: uuid::Uuid) {
        if let Some(eid) = self.eid(uuid)
            && let Some(p) = self.server.players().players.get(&eid)
            && p.conn.is_bedrock()
        {
            crate::bedrock_forms::clear_player_forms(uuid);
            p.conn.send_bedrock(beichen_net::BedrockOutboundEvent::CloseForms);
            return;
        }
        self.send_to(
            uuid,
            mc_protocol::packets::play_clientbound_ui::ClearDialog::ID,
            &mc_protocol::packets::play_clientbound_ui::ClearDialog,
        );
    }
}

impl wit::dialogs::Host for ServerCtx {
    fn show(&mut self, player: wit::types::PlayerId, dialog: wit::dialogs::Dialog) -> R<()> {
        let built = dialog_of(&mut self.json_memo, &dialog);
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        match built {
            Some(built) => api.show_dialog(uuid, &built),
            None => tracing::warn!("[plugin] dialog refused: a body item stack does not decode"),
        }
        Ok(())
    }

    fn clear(&mut self, player: wit::types::PlayerId) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.clear_dialog(uuid);
        Ok(())
    }
}
