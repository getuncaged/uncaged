//! The warning about a message that won't fit in the model's context window (#139). The
//! message is held back, in the input or the queue, until the user decides what to do.

use uncaged_core::execution_mode::AppExecutionMode;
use uncaged_core::ui::radius;
use uncaged_ui::elements::{
    Border, ChildView, Container, CornerRadius, CrossAxisAlignment, Element, Empty, Flex,
    ParentElement, Radius, Text, Wrap,
};
use uncaged_ui::fonts::{Properties, Weight};
use uncaged_ui::{
    AppContext, Entity, SingletonEntity, TypedActionView, View, ViewContext, ViewHandle,
};

use super::slash_command_model::SlashCommandEntryState;
use super::slash_commands::{slash_command_is_submitted_as_prompt, SlashCommandTrigger};
use super::{Input, InputAction, InputSuggestionsMode};
use crate::ai::agent::conversation::AIConversationId;
use crate::ai::blocklist::agent_view::AgentViewEntryOrigin;
use crate::ai::blocklist::usage::context::tokens_over;
use crate::ai::blocklist::{
    AttachedText, BlocklistAIHistoryModel, InputConfig, InputType, QueuedQueryId, QueuedQueryModel,
    SlashCommandRequest,
};
use crate::ai::skills::SkillManager;
use crate::appearance::Appearance;
use crate::search::slash_command_menu::static_commands::commands;
use crate::settings_view::format_tokens;
use crate::view_components::action_button::{ActionButton, ButtonSize, SecondaryTheme};
use crate::workspace::WorkspaceAction;

/// Where the message is while it's held back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeldMessage {
    Input,
    /// Still in the queue, because the input is in use or the agent is replying.
    Queued(QueuedQueryId),
}

/// How far a message is over the space there is for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Excess {
    /// Tokens over the usable space, with the conversation the message goes to.
    pub over: u32,
    /// Whether that conversation takes some of the space.
    pub has_conversation: bool,
    /// Whether the message would fit without it.
    pub fits_alone: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FitWarning {
    pub message: HeldMessage,
    /// The conversation the message goes to; `None` for a new one.
    pub conversation_id: Option<AIConversationId>,
    pub excess: Excess,
}

impl FitWarning {
    fn title(&self) -> &'static str {
        match self.message {
            HeldMessage::Input => "This message won't fit.",
            HeldMessage::Queued(_) => "The queued message won't fit.",
        }
    }

    fn details(&self) -> String {
        let subject = if self.excess.has_conversation {
            "The conversation would be"
        } else {
            "It's"
        };
        let over = self.excess.over;
        let unit = if over == 1 { "token" } else { "tokens" };
        format!(
            "{subject} ~{} {unit} over the usable space (estimated).",
            format_tokens(over)
        )
    }

    /// The message in the queue it's about.
    fn queued_row(self) -> Option<(AIConversationId, QueuedQueryId)> {
        match self.message {
            HeldMessage::Input => None,
            HeldMessage::Queued(query_id) => Some((self.conversation_id?, query_id)),
        }
    }

    /// Whether a new conversation would help, and can take the message from the input.
    fn offers_new_conversation(&self) -> bool {
        match self.message {
            HeldMessage::Input => self.excess.fits_alone,
            HeldMessage::Queued(_) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FitWarningAction {
    ChangeLimits,
    NewConversation,
    SendAnyway,
}

/// The card above the input. Empty while nothing is held back.
pub(super) struct FitWarningView {
    warning: Option<FitWarning>,
    change_limits_button: ViewHandle<ActionButton>,
    new_conversation_button: ViewHandle<ActionButton>,
    send_anyway_button: ViewHandle<ActionButton>,
}

impl FitWarningView {
    pub fn new(ctx: &mut ViewContext<Self>) -> Self {
        let mut button = |label: &'static str, action: FitWarningAction| {
            ctx.add_typed_action_view(move |_| {
                ActionButton::new(label, SecondaryTheme)
                    .with_size(ButtonSize::Small)
                    .on_click(move |ctx| ctx.dispatch_typed_action(action))
            })
        };
        Self {
            warning: None,
            change_limits_button: button("Change limits", FitWarningAction::ChangeLimits),
            new_conversation_button: button("New conversation", FitWarningAction::NewConversation),
            send_anyway_button: button("Send anyway", FitWarningAction::SendAnyway),
        }
    }

    pub fn warning(&self) -> Option<FitWarning> {
        self.warning
    }

    fn set_warning(&mut self, warning: Option<FitWarning>, ctx: &mut ViewContext<Self>) {
        if self.warning != warning {
            self.warning = warning;
            ctx.notify();
        }
    }
}

impl Entity for FitWarningView {
    type Event = FitWarningAction;
}

impl TypedActionView for FitWarningView {
    type Action = FitWarningAction;

    fn handle_action(&mut self, action: &FitWarningAction, ctx: &mut ViewContext<Self>) {
        ctx.emit(*action);
    }
}

impl View for FitWarningView {
    fn ui_name() -> &'static str {
        "FitWarningView"
    }

    fn render(&self, app: &AppContext) -> Box<dyn Element> {
        let Some(warning) = self.warning else {
            return Empty::new().finish();
        };
        let appearance = Appearance::as_ref(app);
        let theme = appearance.theme();
        let text = |text: String| {
            Text::new(text, appearance.ui_font_family(), appearance.ui_font_size())
                .with_color(theme.main_text_color(theme.background()).into_solid())
                .soft_wrap(true)
        };
        let mut buttons = Wrap::row()
            .with_spacing(8.)
            .with_run_spacing(8.)
            .with_child(ChildView::new(&self.change_limits_button).finish());
        if warning.offers_new_conversation() {
            buttons.add_child(ChildView::new(&self.new_conversation_button).finish());
        }
        buttons.add_child(ChildView::new(&self.send_anyway_button).finish());
        let card = Flex::column()
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_child(
                text(warning.title().to_string())
                    .with_style(Properties::default().weight(Weight::Semibold))
                    .finish(),
            )
            .with_child(
                Container::new(text(warning.details()).finish())
                    .with_margin_top(4.)
                    .with_margin_bottom(10.)
                    .finish(),
            )
            .with_child(buttons.finish());
        // Lined up with the input box, as the queued prompts are.
        Container::new(card.finish())
            .with_horizontal_padding(14.)
            .with_vertical_padding(12.)
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(radius::MEDIUM)))
            .with_border(Border::all(1.).with_border_color(theme.ansi_fg_red()))
            .with_horizontal_margin(6.)
            .with_margin_bottom(4.)
            .finish()
    }
}

/// What the text in the input sends to the model as the user's message.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OutgoingMessage {
    text: String,
    /// Whether it goes to a new conversation, whichever is open. The command that does this
    /// sends nothing that's attached.
    starts_conversation: bool,
}

impl Input {
    /// What sending `text`, which isn't in the input, sends.
    fn outgoing_message(&self, text: &str, ctx: &AppContext) -> Option<OutgoingMessage> {
        let detected = self
            .slash_command_model
            .as_ref(ctx)
            .detect_command(text, ctx);
        self.message_sent_by(text, detected, ctx)
    }

    /// What sending the input's text sends.
    fn outgoing_input(&self, ctx: &AppContext) -> Option<OutgoingMessage> {
        let text = self.buffer_text(ctx);
        let detected = self.detect_command_in_input(&text, ctx);
        self.message_sent_by(&text, detected, ctx)
    }

    /// The command that Enter would run with `text` in the input: none once the user has
    /// dismissed the slash menu, as it's then sent as it's written.
    fn detect_command_in_input(&self, text: &str, ctx: &AppContext) -> SlashCommandEntryState {
        let model = self.slash_command_model.as_ref(ctx);
        match model.state() {
            SlashCommandEntryState::DisabledUntilEmptyBuffer => {
                SlashCommandEntryState::DisabledUntilEmptyBuffer
            }
            SlashCommandEntryState::None
            | SlashCommandEntryState::Composing { .. }
            | SlashCommandEntryState::SlashCommand(_)
            | SlashCommandEntryState::SkillCommand(_) => model.detect_command(text, ctx),
        }
    }

    /// `None` for a command that sends no message, or one that makes the conversation
    /// smaller.
    fn message_sent_by(
        &self,
        text: &str,
        detected: SlashCommandEntryState,
        ctx: &AppContext,
    ) -> Option<OutgoingMessage> {
        let to_open_conversation = |text: String| OutgoingMessage {
            text,
            starts_conversation: false,
        };
        if SlashCommandRequest::from_query(text).is_some() {
            return None;
        }
        match detected {
            SlashCommandEntryState::SlashCommand(detected)
                if detected.command.name == commands::CREATE_NEW_PROJECT.name =>
            {
                detected.argument.map(|description| OutgoingMessage {
                    text: description,
                    starts_conversation: true,
                })
            }
            SlashCommandEntryState::SlashCommand(detected) => {
                slash_command_is_submitted_as_prompt(&detected.command)
                    .then(|| to_open_conversation(text.to_string()))
            }
            SlashCommandEntryState::SkillCommand(detected) => {
                let origin = self.ai_controller.as_ref(ctx).skill_path_origin(ctx);
                let skill = SkillManager::as_ref(ctx)
                    .active_skill_by_reference_with_origin(&detected.reference, &origin, ctx)
                    .ok()?;
                let argument = detected.argument.unwrap_or_default();
                Some(to_open_conversation(format!(
                    "{}\n{argument}",
                    skill.content
                )))
            }
            SlashCommandEntryState::None
            | SlashCommandEntryState::Composing { .. }
            | SlashCommandEntryState::DisabledUntilEmptyBuffer => {
                Some(to_open_conversation(text.to_string()))
            }
        }
    }

    /// How far sending `outgoing` to the conversation (a new one if `None`), with what's
    /// attached, would go over the usable space. `None` if it fits or the space isn't known.
    fn excess(
        &self,
        outgoing: Option<OutgoingMessage>,
        conversation_id: Option<AIConversationId>,
        ctx: &AppContext,
    ) -> Option<Excess> {
        // Without a user, nobody would answer the warning.
        if AppExecutionMode::as_ref(ctx).is_autonomous() {
            return None;
        }
        let usable_input = self.agent_input_footer.as_ref(ctx).usable_input()?;
        let outgoing = outgoing?;
        let attached = if outgoing.starts_conversation {
            Vec::new()
        } else {
            self.ai_context_model.as_ref(ctx).attached_texts()
        };
        let message_with = |attached: &[AttachedText]| {
            let attached = attached.iter().map(|attached| attached.text.as_str());
            crate::uncaged::message_tokens(std::iter::once(outgoing.text.as_str()).chain(attached))
        };
        let message = message_with(&attached);
        // A new conversation leaves out the commands run in this one.
        let chosen: Vec<_> = attached
            .into_iter()
            .filter(|attached| !attached.is_auto_attached)
            .collect();
        let conversation = conversation_id
            .filter(|_| !outgoing.starts_conversation)
            .and_then(|id| BlocklistAIHistoryModel::as_ref(ctx).conversation(&id))
            .and_then(|conversation| conversation.estimated_tokens());
        Some(Excess {
            over: tokens_over(conversation, message, usable_input)?,
            has_conversation: conversation.is_some(),
            fits_alone: tokens_over(None, message_with(&chosen), usable_input).is_none(),
        })
    }

    fn selected_conversation_id(&self, ctx: &AppContext) -> Option<AIConversationId> {
        self.ai_context_model
            .as_ref(ctx)
            .selected_conversation_id(ctx)
    }

    fn set_fit_warning(&mut self, warning: Option<FitWarning>, ctx: &mut ViewContext<Self>) {
        if warning.is_some_and(|warning| warning.message == HeldMessage::Input) {
            self.lock_held_message_to_agent_mode(ctx);
        }
        let shown = self.fit_warning.as_ref(ctx).warning();
        if shown == warning {
            return;
        }
        if let Some((conversation_id, query_id)) = shown.and_then(FitWarning::queued_row) {
            // It comes back after the one about the input's message.
            if warning.is_some_and(|warning| warning.message == HeldMessage::Input) {
                self.held_rows.insert(conversation_id, query_id);
            }
        }
        self.fit_warning
            .update(ctx, |view, ctx| view.set_warning(warning, ctx));
        ctx.notify();
    }

    /// A held message is for the agent, even if it reads like a command, and what was typed
    /// after an agent trigger (`>`) has lost it by now. Autodetection mustn't make the next
    /// Enter run it in the shell. Sending the message unlocks the mode again.
    fn lock_held_message_to_agent_mode(&mut self, ctx: &mut ViewContext<Self>) {
        let locked = InputConfig {
            input_type: InputType::AI,
            is_locked: true,
        };
        if self.ai_input_model.as_ref(ctx).input_config() == locked {
            return;
        }
        self.ai_input_model.update(ctx, |model, ctx| {
            model.set_input_config(locked, false, None, ctx);
        });
    }

    /// A held message that the user moved to a new conversation has no warning there, but
    /// it's still a message until it's sent, cleared or made a command by the user. Opening
    /// a conversation and running a command both unlock the mode.
    fn keep_moved_message_in_agent_mode(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.is_moved_message_in_input {
            return;
        }
        if self.buffer_text(ctx).is_empty()
            || !self.ai_input_model.as_ref(ctx).is_ai_input_enabled()
        {
            self.is_moved_message_in_input = false;
        } else {
            self.lock_held_message_to_agent_mode(ctx);
        }
    }

    /// Call before sending what's in the input, or after putting a message there. If it
    /// won't fit, it stays there with a warning, and this returns true: don't send it.
    pub(crate) fn holds_back_input(&mut self, ctx: &mut ViewContext<Self>) -> bool {
        if self.is_sending_anyway {
            return false;
        }
        let conversation_id = self.selected_conversation_id(ctx);
        let warning = self
            .excess(self.outgoing_input(ctx), conversation_id, ctx)
            .map(|excess| FitWarning {
                message: HeldMessage::Input,
                conversation_id,
                excess,
            });
        self.set_fit_warning(warning, ctx);
        warning.is_some()
    }

    /// Call when the user sends `prompt`, which isn't in the input, to `conversation_id`. If
    /// it won't fit, it's put there with a warning, and this returns true: don't send it.
    /// Only for the open conversation, as that's where the input sends.
    pub(crate) fn holds_back_prompt(
        &mut self,
        prompt: &str,
        conversation_id: AIConversationId,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        let outgoing = self.outgoing_message(prompt, ctx);
        let is_held_back = self.holds_back_outgoing(prompt, outgoing, conversation_id, ctx);
        if is_held_back {
            self.focus_input_box(ctx);
        }
        is_held_back
    }

    /// Like [`Self::holds_back_prompt`], for a prompt that's sent as it's written, even if
    /// it reads like a command.
    pub(crate) fn holds_back_literal_prompt(
        &mut self,
        prompt: &str,
        conversation_id: AIConversationId,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        let outgoing = self.message_sent_by(prompt, SlashCommandEntryState::None, ctx);
        let is_held_back = self.holds_back_outgoing(prompt, outgoing, conversation_id, ctx);
        if is_held_back {
            self.focus_input_box(ctx);
        }
        is_held_back
    }

    /// Doesn't focus the input: the user may be typing somewhere else.
    fn holds_back_outgoing(
        &mut self,
        prompt: &str,
        outgoing: Option<OutgoingMessage>,
        conversation_id: AIConversationId,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        if self.is_sending_anyway || self.selected_conversation_id(ctx) != Some(conversation_id) {
            return false;
        }
        let Some(excess) = self.excess(outgoing, Some(conversation_id), ctx) else {
            return false;
        };
        self.replace_buffer_content(prompt, ctx);
        let warning = FitWarning {
            message: HeldMessage::Input,
            conversation_id: Some(conversation_id),
            excess,
        };
        self.set_fit_warning(Some(warning), ctx);
        true
    }

    /// Call before sending a message from the queue. If it won't fit, this returns true:
    /// don't send it. It goes to the input with a warning, or stays in the queue while the
    /// input is in use or the agent is still replying. With another conversation open, it
    /// also stays in the queue, and the warning waits for its conversation to be opened.
    ///
    /// The queue sends by itself, so this doesn't focus the input.
    pub(super) fn holds_back_queued_prompt(
        &mut self,
        prompt: &str,
        conversation_id: AIConversationId,
        query_id: QueuedQueryId,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        if self.is_sending_anyway {
            return false;
        }
        let outgoing = self.outgoing_message(prompt, ctx);
        let Some(excess) = self.excess(outgoing.clone(), Some(conversation_id), ctx) else {
            return false;
        };
        // Out of the queue, it wouldn't hold back the rows after it when the reply, or the
        // queued command that's running, is done.
        let is_busy = is_busy(conversation_id, ctx);
        let is_open = self.selected_conversation_id(ctx) == Some(conversation_id);
        let stays_in_queue = !is_open || is_busy || self.is_input_in_use(ctx);
        if stays_in_queue && !is_busy && is_first_row(conversation_id, query_id, ctx) {
            self.missed_rows.insert(conversation_id, query_id);
        }
        if !is_open {
            self.held_rows.insert(conversation_id, query_id);
            return true;
        }
        if stays_in_queue {
            let warning = FitWarning {
                message: HeldMessage::Queued(query_id),
                conversation_id: Some(conversation_id),
                excess,
            };
            self.set_fit_warning(Some(warning), ctx);
            return true;
        }
        let attachments = QueuedQueryModel::as_ref(ctx)
            .attachments_for(conversation_id, query_id)
            .to_vec();
        QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
            model.remove_fired_row(conversation_id, query_id, ctx);
        });
        self.ai_context_model.update(ctx, |context_model, ctx| {
            context_model.append_pending_attachments(attachments, ctx);
        });
        self.holds_back_outgoing(prompt, outgoing, conversation_id, ctx)
    }

    /// Whether a message put in the input would mix with something the user is doing there.
    pub(crate) fn is_input_in_use(&self, ctx: &AppContext) -> bool {
        !self.buffer_text(ctx).is_empty()
            // A menu puts back the text from before it was opened.
            || !self.suggestions_mode_model.as_ref(ctx).is_closed()
            || self.is_processing_attached_images
            || !self
                .ai_context_model
                .as_ref(ctx)
                .pending_attachments()
                .is_empty()
    }

    /// Call when a conversation is opened or a warning goes: warns about a queued message
    /// that was held back while there was no place for its own warning.
    pub(super) fn show_held_row(&mut self, ctx: &mut ViewContext<Self>) {
        if self.fit_warning.as_ref(ctx).warning().is_some() {
            return;
        }
        let Some(conversation_id) = self.selected_conversation_id(ctx) else {
            return;
        };
        let Some(query_id) = self.held_rows.remove(&conversation_id) else {
            return;
        };
        let warning = queued_text(conversation_id, query_id, ctx)
            .and_then(|text| {
                let outgoing = self.outgoing_message(&text, ctx);
                self.excess(outgoing, Some(conversation_id), ctx)
            })
            .map(|excess| FitWarning {
                message: HeldMessage::Queued(query_id),
                conversation_id: Some(conversation_id),
                excess,
            });
        self.set_fit_warning(warning, ctx);
    }

    /// Call when anything the warning goes by may have changed: it stays, with the new
    /// numbers, only while the message is still there and still doesn't fit.
    pub(super) fn refresh_fit_warning(&mut self, ctx: &mut ViewContext<Self>) {
        self.keep_moved_message_in_agent_mode(ctx);
        if let Some(shown) = self.fit_warning.as_ref(ctx).warning() {
            self.update_shown_warning(shown, ctx);
        }
        self.show_held_row(ctx);
        // The queue gets another turn when a new reply is done.
        self.missed_rows.retain(|conversation_id, query_id| {
            queued_text(*conversation_id, *query_id, ctx).is_some()
                && !is_busy(*conversation_id, ctx)
        });
    }

    fn update_shown_warning(&mut self, shown: FitWarning, ctx: &mut ViewContext<Self>) {
        let is_open = self.selected_conversation_id(ctx) == shown.conversation_id;
        let outgoing = match shown.message {
            HeldMessage::Input => {
                // In Terminal mode it's a command.
                let is_message = !self.buffer_text(ctx).is_empty()
                    && self.ai_input_model.as_ref(ctx).is_ai_input_enabled();
                is_message.then(|| self.outgoing_input(ctx)).flatten()
            }
            HeldMessage::Queued(query_id) => {
                if let Some(conversation_id) = shown.conversation_id.filter(|_| !is_open) {
                    self.held_rows.insert(conversation_id, query_id);
                }
                shown
                    .conversation_id
                    .and_then(|id| queued_text(id, query_id, ctx))
                    .and_then(|text| self.outgoing_message(&text, ctx))
            }
        };
        let warning = outgoing
            .filter(|_| is_open)
            .and_then(|outgoing| self.excess(Some(outgoing), shown.conversation_id, ctx))
            .map(|excess| FitWarning { excess, ..shown });
        self.set_fit_warning(warning, ctx);
    }

    /// Call when the space may have changed, or a conversation was opened: sends the queued
    /// message whose turn came and went while it didn't fit, if it does now. Nobody asked
    /// for it at this moment, so it mustn't get in the way of anything else that's running
    /// in this terminal, and it must be sure to fit.
    pub(super) fn send_missed_row(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(conversation_id) = self.selected_conversation_id(ctx) else {
            return;
        };
        let Some(query_id) = self.missed_rows.get(&conversation_id).copied() else {
            return;
        };
        let queue = QueuedQueryModel::as_ref(ctx);
        // The user may have put another row first.
        let is_first = is_first_row(conversation_id, query_id, ctx);
        let is_being_edited = queue.editing_row(conversation_id) == Some(query_id);
        if !is_first || is_being_edited || self.is_terminal_busy(ctx) {
            return;
        }
        if self.agent_input_footer.as_ref(ctx).usable_input().is_none() {
            return;
        }
        // What the user attached is for the message they're writing, but would go with this
        // one.
        let context_model = self.ai_context_model.as_ref(ctx);
        let has_attached_text = context_model
            .attached_texts()
            .iter()
            .any(|attached| !attached.is_auto_attached);
        if has_attached_text {
            return;
        }
        let Some(text) = queued_text(conversation_id, query_id, ctx) else {
            return;
        };
        let outgoing = self.outgoing_message(&text, ctx);
        if outgoing.is_none() || self.excess(outgoing, Some(conversation_id), ctx).is_some() {
            return;
        }
        self.missed_rows.remove(&conversation_id);
        if self.submit_queued_prompt(text, conversation_id, query_id, ctx) {
            QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                model.remove_fired_row(conversation_id, query_id, ctx);
            });
        }
    }

    /// Call when the user has edited a queued message. One they made fit is theirs to send:
    /// its warning is gone, so it mustn't go out at some later moment.
    pub(super) fn forget_missed_row_if_it_fits(
        &mut self,
        conversation_id: AIConversationId,
        query_id: QueuedQueryId,
        ctx: &AppContext,
    ) {
        if self.missed_rows.get(&conversation_id) != Some(&query_id) {
            return;
        }
        let outgoing = queued_text(conversation_id, query_id, ctx)
            .and_then(|text| self.outgoing_message(&text, ctx));
        if self.excess(outgoing, Some(conversation_id), ctx).is_none() {
            self.missed_rows.remove(&conversation_id);
        }
    }

    /// Whether anything is running in this terminal: a reply or a subagent in any of its
    /// conversations (sending a message cancels the active one's), or a command (the
    /// message would go to an agent for that command).
    fn is_terminal_busy(&self, ctx: &AppContext) -> bool {
        BlocklistAIHistoryModel::as_ref(ctx)
            .all_live_conversations_for_terminal_view(self.terminal_view_id)
            .any(|conversation| {
                // Can stay true after its command was stopped. That only makes this wait.
                conversation.has_active_subagent() || is_busy(conversation.id(), ctx)
            })
            || self
                .model
                .lock()
                .block_list()
                .active_block()
                .is_active_and_long_running()
    }

    /// Hides the warning. Returns whether there was one.
    pub(super) fn dismiss_fit_warning(&mut self, ctx: &mut ViewContext<Self>) -> bool {
        let shown = self.fit_warning.as_ref(ctx).warning();
        if let Some((conversation_id, query_id)) = shown.and_then(FitWarning::queued_row) {
            // The user has seen it and left it in the queue.
            if self.missed_rows.get(&conversation_id) == Some(&query_id) {
                self.missed_rows.remove(&conversation_id);
            }
        }
        self.set_fit_warning(None, ctx);
        self.show_held_row(ctx);
        shown.is_some()
    }

    pub(super) fn handle_fit_warning_action(
        &mut self,
        action: &FitWarningAction,
        ctx: &mut ViewContext<Self>,
    ) {
        match action {
            FitWarningAction::ChangeLimits => {
                ctx.dispatch_typed_action_deferred(WorkspaceAction::SetContextWindow);
            }
            // The input keeps its text and attachments.
            FitWarningAction::NewConversation => {
                self.is_moved_message_in_input = self
                    .ai_context_model
                    .as_ref(ctx)
                    .can_start_new_conversation();
                self.handle_action(
                    &InputAction::StartNewAgentConversation {
                        origin: AgentViewEntryOrigin::Input {
                            was_prompt_autodetected: false,
                            was_mode_explicitly_chosen: false,
                        },
                    },
                    ctx,
                );
                self.focus_input_box(ctx);
            }
            FitWarningAction::SendAnyway => self.send_held_message(ctx),
        }
    }

    /// Sends the message the warning is about, whatever its size.
    fn send_held_message(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(warning) = self.fit_warning.as_ref(ctx).warning() else {
            return;
        };
        self.set_fit_warning(None, ctx);
        self.is_sending_anyway = true;
        match warning.message {
            HeldMessage::Input => self.send_held_input(ctx),
            HeldMessage::Queued(query_id) => {
                if let Some(conversation_id) = warning.conversation_id {
                    self.send_held_row(conversation_id, query_id, ctx);
                }
            }
        }
        self.is_sending_anyway = false;
    }

    /// Sends the input's text as it is. Unlike Enter, this doesn't pick what an open menu
    /// has selected.
    fn send_held_input(&mut self, ctx: &mut ViewContext<Self>) {
        if self
            .suggestions_mode_model
            .as_ref(ctx)
            .is_inline_menu_open()
        {
            self.suggestions_mode_model.update(ctx, |model, ctx| {
                model.set_mode(InputSuggestionsMode::Closed, ctx);
            });
        }
        let text = self.buffer_text(ctx);
        let handled = match self.detect_command_in_input(&text, ctx) {
            SlashCommandEntryState::SlashCommand(detected) => self.execute_slash_command(
                &detected.command,
                detected.argument.as_ref(),
                SlashCommandTrigger::input(),
                /*is_queued_prompt*/ false,
                ctx,
            ),
            SlashCommandEntryState::SkillCommand(detected) => {
                self.execute_skill_command(detected.reference, detected.argument, None, None, ctx)
            }
            SlashCommandEntryState::None
            | SlashCommandEntryState::Composing { .. }
            | SlashCommandEntryState::DisabledUntilEmptyBuffer => false,
        };
        if handled {
            // A plain message does this itself.
            self.ai_input_model.update(ctx, |model, ctx| {
                model.handle_input_buffer_submitted(ctx);
            });
        } else {
            self.submit_ai_query(None, ctx);
        }
        self.focus_input_box(ctx);
    }

    fn send_held_row(
        &mut self,
        conversation_id: AIConversationId,
        query_id: QueuedQueryId,
        ctx: &mut ViewContext<Self>,
    ) {
        // What's sent is what the row says now.
        if QueuedQueryModel::as_ref(ctx).editing_row(conversation_id) == Some(query_id) {
            if let Some(panel) = self.queued_prompts_panel.clone() {
                panel.update(ctx, |panel, ctx| panel.commit_edit(ctx));
            }
        }
        if let Some(text) = queued_text(conversation_id, query_id, ctx) {
            self.send_queued_row_immediately(
                conversation_id,
                query_id,
                text,
                /*is_command*/ false,
                ctx,
            );
        }
    }
}

/// Whether the conversation is still doing something. The queue gets a turn when it's done.
fn is_busy(conversation_id: AIConversationId, ctx: &AppContext) -> bool {
    let is_replying = BlocklistAIHistoryModel::as_ref(ctx)
        .conversation(&conversation_id)
        // A new one is in progress before anything is sent.
        .filter(|conversation| !conversation.is_empty())
        .is_some_and(|conversation| !conversation.status().is_done());
    is_replying || QueuedQueryModel::as_ref(ctx).has_command_in_flight(conversation_id)
}

fn is_first_row(
    conversation_id: AIConversationId,
    query_id: QueuedQueryId,
    ctx: &AppContext,
) -> bool {
    QueuedQueryModel::as_ref(ctx)
        .queue(conversation_id)
        .first()
        .is_some_and(|row| row.id() == query_id)
}

/// The text of a message in the queue, if it's still there.
fn queued_text(
    conversation_id: AIConversationId,
    query_id: QueuedQueryId,
    ctx: &AppContext,
) -> Option<String> {
    QueuedQueryModel::as_ref(ctx)
        .queue(conversation_id)
        .iter()
        .find(|row| row.id() == query_id)
        .map(|row| row.text().to_string())
}

#[cfg(test)]
#[path = "fit_warning_tests.rs"]
mod tests;
