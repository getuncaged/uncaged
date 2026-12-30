use uncaged_core::features::FeatureFlag;
use uncaged_core::ui::appearance::Appearance;
use uncaged_ui::keymap::Keystroke;
use uncaged_ui::{EntityId, SingletonEntity, ViewContext};

use crate::ai::agent::conversation::AIConversationId;
use crate::ai::blocklist::agent_view::{
    AgentViewEntryOrigin, AutoTriggerBehavior, DismissalStrategy, EnterAgentViewError,
    EphemeralMessage, ENTER_OR_EXIT_CONFIRMATION_WINDOW,
};
use crate::ai::blocklist::history_model::CloudConversationData;
use crate::ai::blocklist::BlocklistAIHistoryModel;
use crate::global_resource_handles::GlobalResourceHandlesProvider;
use crate::persistence::ModelEvent;
use crate::terminal::input::message_bar::{Message, MessageItem};
use crate::terminal::view::load_ai_conversation::{
    RestoreConversationEntryBehavior, RestoredAIConversation,
};
use crate::terminal::TerminalView;
use crate::view_components::DismissibleToast;
use crate::workspace::ToastStack;

pub const ENTER_AGAIN_TO_SEND_MESSAGE_ID: &str = "enter_again_to_send";

impl TerminalView {
    pub fn enter_agent_view(
        &mut self,
        initial_prompt: Option<String>,
        conversation_id: Option<AIConversationId>,
        origin: AgentViewEntryOrigin,
        ctx: &mut ViewContext<Self>,
    ) {
        if let Some(id) = conversation_id {
            self.enter_agent_view_for_conversation(initial_prompt, origin, id, ctx);
        } else {
            self.enter_agent_view_for_new_conversation(initial_prompt, origin, ctx);
        }
    }

    pub fn enter_agent_view_for_new_conversation(
        &mut self,
        initial_prompt: Option<String>,
        origin: AgentViewEntryOrigin,
        ctx: &mut ViewContext<Self>,
    ) {
        // Don't allow starting a new conversation while the agent is in control. 3p cloud
        // viewers enter agent view to wrap an existing run's content and are not starting a
        // new conversation, so they are exempt from this guard.
        if !matches!(&origin, AgentViewEntryOrigin::ThirdPartyCloudAgent)
            && !self
                .ai_context_model
                .as_ref(ctx)
                .can_start_new_conversation()
        {
            let window_id = ctx.window_id();
            ToastStack::handle(ctx).update(ctx, |toast_stack, ctx| {
                toast_stack.add_ephemeral_toast(
                    DismissibleToast::error(
                        "Cannot start a new conversation while agent is monitoring a command."
                            .to_string(),
                    ),
                    window_id,
                    ctx,
                );
            });
            return;
        }

        if let Err(e) = self.try_enter_agent_view(initial_prompt, origin.clone(), None, ctx) {
            log::error!(
                "Failed to enter agent view for new conversation from origin {:?}: {:?}",
                origin,
                e
            );
            self.show_error_toast(e.to_string(), ctx);
        }
        self.redetermine_global_focus(ctx);
    }

    // Enters the agent view for a restored CLI agent transcript, setting the title using the
    // restored CLI conversation metadata if we have it.
    pub(crate) fn enter_agent_view_for_restored_cli_agent(
        &mut self,
        fallback_title: String,
        ctx: &mut ViewContext<Self>,
    ) -> Option<AIConversationId> {
        let origin = AgentViewEntryOrigin::ThirdPartyCloudAgent;

        match self.try_enter_agent_view(None, origin.clone(), None, ctx) {
            Ok(conversation_id) => {
                let title = fallback_title.trim();
                if !title.is_empty() {
                    BlocklistAIHistoryModel::handle(ctx).update(ctx, |history, _| {
                        if let Some(conversation) = history.conversation_mut(&conversation_id) {
                            conversation.set_fallback_display_title(title.to_owned());
                        }
                    });
                }
                self.redetermine_global_focus(ctx);
                Some(conversation_id)
            }
            Err(e) => {
                log::error!(
                    "Failed to enter agent view for restored CLI agent from origin {:?}: {:?}",
                    origin,
                    e
                );
                self.show_error_toast(e.to_string(), ctx);
                self.redetermine_global_focus(ctx);
                None
            }
        }
    }

    pub fn enter_agent_view_for_conversation(
        &mut self,
        initial_prompt: Option<String>,
        origin: AgentViewEntryOrigin,
        conversation_id: AIConversationId,
        ctx: &mut ViewContext<Self>,
    ) {
        let history_model = BlocklistAIHistoryModel::handle(ctx);
        let (in_memory_conversation, is_live) = {
            let history_model_ref = history_model.as_ref(ctx);
            let in_memory_conversation = history_model_ref.conversation(&conversation_id).cloned();
            let is_live = in_memory_conversation.is_some()
                && history_model_ref
                    .all_live_conversations_for_terminal_view(self.view_id)
                    .any(|conversation| conversation.id() == conversation_id);
            (in_memory_conversation, is_live)
        };

        if is_live {
            if let Err(e) = self.try_enter_agent_view(
                initial_prompt.clone(),
                origin.clone(),
                Some(conversation_id),
                ctx,
            ) {
                log::error!(
                    "Failed to enter agent view for existing conversation ({:?}) from origin {:?}: {:?}",
                    conversation_id,
                    origin,
                    e
                );
                self.show_error_toast(e.to_string(), ctx);
            }
        } else if let Some(conversation) = in_memory_conversation {
            self.restore_conversation_after_view_creation(
                RestoredAIConversation::new(conversation),
                false,
                RestoreConversationEntryBehavior::PreserveAgentViewState,
                ctx,
            );
            if let Err(e) = self.try_enter_agent_view(
                initial_prompt.clone(),
                origin.clone(),
                Some(conversation_id),
                ctx,
            ) {
                log::error!(
                    "Failed to enter agent view for restored in-memory conversation ({:?}) from origin {:?}: {:?}",
                    conversation_id,
                    origin,
                    e
                );
                self.show_error_toast(e.to_string(), ctx);
            }
        } else {
            let conversation_id_copy = conversation_id;
            let future = history_model
                .as_ref(ctx)
                .load_conversation_data(conversation_id_copy);
            ctx.spawn(future, move |me, conversation, ctx| {
                let Some(conversation) = conversation else {
                    me.show_error_toast(
                        format!("Failed to load conversation with id: {conversation_id}"),
                        ctx,
                    );
                    return;
                };
                // For Oz conversations, restore data and then re-enter agent view (the
                // conversation will be in memory after restoration).
                // For CLI agent conversations, restore the block snapshot only. Because we
                // don't update the in-memory model in this case, attempting to re-enter agent
                // view will trigger an infinite loop of fetching and loading conversation data
                // from the server.
                #[allow(clippy::type_complexity)]
                let on_restored: Box<
                    dyn FnOnce(&mut Self, &mut ViewContext<Self>),
                > = if matches!(&conversation, CloudConversationData::Oz(_)) {
                    Box::new(move |me, ctx| {
                        me.enter_agent_view_for_conversation(
                            initial_prompt,
                            origin,
                            conversation_id,
                            ctx,
                        );
                    })
                } else {
                    if !FeatureFlag::AgentHarness.is_enabled() {
                        log::warn!("AgentHarness flag is disabled; ignoring CLI agent conversation {conversation_id}");
                        return;
                    }
                    Box::new(|_, _| {})
                };
                let is_local = BlocklistAIHistoryModel::handle(ctx)
                    .as_ref(ctx)
                    .get_conversation_metadata(&conversation_id)
                    .is_some_and(|m| m.has_local_data);
                me.restore_conversation_and_directory_context(
                    conversation,
                    false,
                    RestoreConversationEntryBehavior::PreserveAgentViewState,
                    is_local,
                    on_restored,
                    ctx,
                );
            });
        }
    }

    pub(super) fn try_enter_agent_view(
        &mut self,
        initial_prompt: Option<String>,
        origin: AgentViewEntryOrigin,
        conversation_id: Option<AIConversationId>,
        ctx: &mut ViewContext<Self>,
    ) -> Result<AIConversationId, EnterAgentViewError> {
        // Capture pending context block IDs before entering agent view.
        let pending_attached_blocks = self
            .ai_context_model
            .as_ref(ctx)
            .pending_context_block_ids()
            .clone();
        let previous_conversation_id = self
            .agent_view_controller
            .as_ref(ctx)
            .agent_view_state()
            .active_conversation_id();
        let was_in_agent_view_already = previous_conversation_id.is_some();

        let conversation_id = self.agent_view_controller.update(ctx, |controller, ctx| {
            controller.try_enter_agent_view(conversation_id, origin.clone(), ctx)
        })?;

        // The commands run in the conversation before go with its messages, not with this
        // one's. The model also drops them when it hears of the change, but the initial
        // prompt is sent before that.
        if previous_conversation_id.is_some_and(|id| id != conversation_id) {
            self.ai_context_model
                .update(ctx, |model, _| model.clear_auto_attached_blocks());
        }

        // Associate pending context blocks with the new conversation so they remain
        // visible in the agent view. This must happen after the conversation is created
        // but before any re-filtering of pending context block IDs occurs.
        if !pending_attached_blocks.is_empty() {
            let attached_blocks = self
                .model
                .lock()
                .block_list_mut()
                .associate_blocks_with_conversation(
                    pending_attached_blocks.iter(),
                    conversation_id,
                );

            // Persist the updated visibility for each modified block
            if let Some(sender) = GlobalResourceHandlesProvider::as_ref(ctx)
                .get()
                .model_event_sender
                .as_ref()
            {
                for (block_id, agent_view_visibility) in attached_blocks {
                    if let Err(e) = sender.send(ModelEvent::UpdateBlockAgentViewVisibility {
                        block_id: block_id.to_string(),
                        agent_view_visibility: agent_view_visibility.into(),
                    }) {
                        log::error!("Error sending UpdateBlockAgentViewVisibility event: {e:?}");
                    }
                }
            }
        }

        // Show ephemeral message when entering agent view via input with a prompt
        if let Some(initial_prompt) = initial_prompt {
            let should_auto_submit = match origin.should_autotrigger_request() {
                AutoTriggerBehavior::Always => true,
                AutoTriggerBehavior::InAgentView => was_in_agent_view_already,
                AutoTriggerBehavior::Never => false,
            };
            if should_auto_submit {
                // Clear the "enter again to send" ephemeral message if it's currently showing
                self.ephemeral_message_model.update(ctx, |model, ctx| {
                    if model
                        .current_message()
                        .and_then(|msg| msg.id())
                        .is_some_and(|id| id == ENTER_AGAIN_TO_SEND_MESSAGE_ID)
                    {
                        model.clear_message(ctx);
                    }
                });

                let is_from_input = matches!(origin, AgentViewEntryOrigin::Input { .. });
                let is_held_back = self.input.update(ctx, |input, ctx| {
                    let is_held_back =
                        input.holds_back_literal_prompt(&initial_prompt, conversation_id, ctx);
                    if is_from_input && !is_held_back {
                        input.stop_loading_images(ctx);
                    }
                    is_held_back
                });
                if !is_held_back {
                    self.ai_controller.update(ctx, |controller, ctx| {
                        controller.send_user_query_in_conversation(
                            initial_prompt,
                            conversation_id,
                            ctx,
                        );
                    });
                }
            } else {
                let appearance = Appearance::handle(ctx).as_ref(ctx);
                let message = Message::new(vec![
                    MessageItem::keystroke(Keystroke {
                        key: "enter".to_owned(),
                        ..Default::default()
                    }),
                    MessageItem::text("again to send to agent"),
                ])
                .with_text_color(appearance.theme().ansi_fg_magenta());
                self.ephemeral_message_model.update(ctx, |model, ctx| {
                    // Keep this explicit (instead of relying on the default message duration) so
                    // "enter again to send" stays aligned with the broader confirmation cadence.
                    model.show_ephemeral_message(
                        EphemeralMessage::new(
                            message,
                            DismissalStrategy::Timer(ENTER_OR_EXIT_CONFIRMATION_WINDOW),
                        )
                        .with_id(ENTER_AGAIN_TO_SEND_MESSAGE_ID),
                        ctx,
                    );
                });

                self.input.update(ctx, |input, ctx| {
                    input.replace_buffer_content(&initial_prompt, ctx);
                });
            }
        }

        Ok(conversation_id)
    }

    /// Retags the rich content view with the given id so it renders under `conversation_id`'s
    /// agent view. Updates both the local `rich_content_views` entry and the block list so
    /// `should_hide_for_agent_view_state` picks up the new association.
    pub(super) fn set_rich_content_agent_view_conversation_id(
        &mut self,
        rich_content_view_id: EntityId,
        conversation_id: AIConversationId,
    ) {
        let Some(rich_content) = self
            .rich_content_views
            .iter_mut()
            .find(|rich_content| rich_content.view_id() == rich_content_view_id)
        else {
            return;
        };

        rich_content.set_agent_view_conversation_id(Some(conversation_id));
        self.model
            .lock()
            .block_list_mut()
            .update_agent_view_conversation_id_for_rich_content(
                rich_content_view_id,
                Some(conversation_id),
            );
    }
}
