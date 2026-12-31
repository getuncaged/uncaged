use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ::ai::api_keys::CustomEndpoint;
use uncaged_core::ui::theme::color::internal_colors;
use uncaged_editor::editor::NavigationKey;
use uncaged_ui::elements::{
    Border, ChildView, ClippedScrollStateHandle, ClippedScrollable, ConstrainedBox, Container,
    CornerRadius, CrossAxisAlignment, Empty, Expanded, Fill as ElementFill, Flex, MainAxisSize,
    MouseStateHandle, ParentElement, Radius, Rect, SavePosition, ScrollTarget,
    ScrollToPositionMode, ScrollbarWidth, Shrinkable, Text,
};
use uncaged_ui::fonts::FamilyId;
use uncaged_ui::ui_components::button::ButtonVariant;
use uncaged_ui::ui_components::components::{Coords, UiComponent, UiComponentStyles};
use uncaged_ui::units::Pixels;
use uncaged_ui::{
    AppContext, Element, Entity, SingletonEntity, TypedActionView, View, ViewContext, ViewHandle,
};
use url::Url;

use super::connection_headers::{ConnectionHeaders, ConnectionHeadersEvent};
use super::token_limits::{
    format_tokens, Budget, DefaultOutput, LimitFields, LimitNote, LimitText,
};
use crate::appearance::{Appearance, AppearanceEvent};
use crate::editor::{
    EditorView, Event as EditorEvent, PropagateAndNoOpNavigationKeys, SingleLineEditorOptions,
    TextOptions,
};
use crate::modal::{Modal, ModalViewState};
use crate::ui_components::icons::Icon;
use crate::uncaged::{
    DiscoveryView, EffortStyleOption, EffortSubject, EffortView, HeaderEdits, HeaderFailure,
    ModelEffortView, ModelLimits, SavedHeaders, Unsent, DEFAULT_EFFORT_LABEL,
};
use crate::view_components::action_button::{ActionButton, DangerSecondaryTheme};
use crate::view_components::{Dropdown, DropdownItem};

pub(super) const LABEL_FONT_SIZE: f32 = 12.;
pub(super) const INPUT_WIDTH: f32 = 480.;
const EFFORT_DROPDOWN_WIDTH: f32 = 200.;
/// The hint under the send-style control.
const EFFORT_STYLE_NOTE: &str = "Most servers take reasoning_effort, OpenRouter takes a \
     reasoning object, and Anthropic takes output_config. Choose Never send for an endpoint that \
     rejects the parameter.";

pub(super) const MODEL_ROW_SPACING: f32 = 16.;
pub(super) const REMOVE_MODEL_BUTTON_COL_WIDTH: f32 = 32.;
pub(super) const MODEL_INPUT_WIDTH: f32 = (INPUT_WIDTH - MODEL_ROW_SPACING) / 2.;

/// Beside the fields, where the scrollbar goes.
const RIGHT_PADDING: f32 = 24.;
const BUDGET_BAR_HEIGHT: f32 = 12.;
const BUDGET_BAR_GAP: f32 = 2.;
/// The least width of either part of the bar, so a small reply still shows, as a dot.
const BUDGET_BAR_MIN_PART: f32 = BUDGET_BAR_HEIGHT;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomEndpointModalEvent {
    Close,
    AddEndpoint {
        name: String,
        url: String,
        api_key: String,
        models: Vec<(String, Option<String>, Option<String>)>,
        effort: EffortChoice,
        /// The output limit of every model without its own. `None` for a CLI agent.
        default_max_output: Option<u32>,
        /// The models whose token limits were edited, with both limits as they should be.
        limits: BTreeMap<String, ModelLimits>,
        /// The changes to the request headers. `None` keeps them.
        headers: Option<HeaderEdits>,
    },
    SaveEndpoint {
        index: usize,
        name: String,
        url: String,
        api_key: String,
        models: Vec<(String, Option<String>, Option<String>)>,
        effort: EffortChoice,
        /// The output limit of every model without its own. `None` for a CLI agent.
        default_max_output: Option<u32>,
        /// The models whose token limits were edited, with both limits as they should be.
        limits: BTreeMap<String, ModelLimits>,
        /// The changes to the request headers. `None` keeps them.
        headers: Option<HeaderEdits>,
    },
    RemoveEndpoint {
        index: usize,
    },
}

/// The effort fields of an Uncaged connection, as the editor saves them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffortChoice {
    /// The chosen level; `None` is Default, which sends nothing.
    pub effort: Option<String>,
    /// The manual **Effort levels**; empty for none.
    pub levels: Vec<String>,
    /// How effort is sent (an [`EffortStyleOption::key`]); `None` keeps the
    /// connection's current style.
    pub style: Option<String>,
}

/// Which Uncaged connection the editor's effort control resolves levels for (the
/// built-in tables are per preset and wire), and the token limits it has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffortContext {
    pub preset: String,
    /// "anthropic" | "openai_compatible" | "cli".
    pub wire: String,
    /// The saved connection being edited; `None` for a new one, which has no discovered
    /// models yet. Its models can be refreshed from the editor, and a CLI agent's levels
    /// are the ones it advertised on this connection.
    pub connection_id: Option<String>,
    /// The output limit of every model without its own.
    pub default_max_output: u32,
    /// The token limits saved for single models.
    pub model_limits: BTreeMap<String, ModelLimits>,
}

/// One of the token limit fields: the connection's, or one of the inspected model's two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitField {
    DefaultOutput,
    ContextWindow,
    MaxOutput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomEndpointModalAction {
    Cancel,
    Save,
    AddModel,
    RemoveModel(usize),
    RemoveEndpoint,
    /// Choose an effort level; `None` is Default.
    SelectEffort(Option<String>),
    /// Choose how effort is sent, by [`EffortStyleOption::key`].
    SelectEffortStyle(String),
    /// Ask the saved connection's provider for its models and their levels again.
    RefreshModels,
    /// Show another model in the per-model inspector. Never changes the model requests
    /// use (GH100 invariant 15).
    InspectModel(String),
    /// Set the inspected model's **Send effort** or **Send reasoning back**.
    SetModelControl {
        subject: EffortSubject,
        dont_send: bool,
    },
    /// **Try again** on the inspected model's `n`th rejection.
    TryAgain(String),
    /// Take a **Don't send** suggestion for the inspected model.
    ApplySuggestion(EffortSubject),
    /// Clear one of the token limit fields. Saved with the other fields.
    ResetLimit(LimitField),
}

/// What kind of backend this modal is editing. The same form serves both an
/// HTTP API endpoint and a locally-installed CLI agent (Uncaged), but the two
/// have different levers: an API needs a URL + key, a CLI needs its command
/// line (invocation + flags). `Cli` swaps the URL field for a "Command" field,
/// hides the API key, and skips URL validation (a command is not a URL).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndpointKind {
    #[default]
    Api,
    Cli,
}

struct ModelRow {
    name_editor: ViewHandle<EditorView>,
    alias_editor: ViewHandle<EditorView>,
    remove_mouse_state: MouseStateHandle,
    config_key: Option<String>,
}

pub struct CustomEndpointModal {
    endpoint_name_editor: ViewHandle<EditorView>,
    endpoint_url_editor: ViewHandle<EditorView>,
    api_key_editor: ViewHandle<EditorView>,
    /// The request headers. Hidden for a connection that can't have any.
    headers: ViewHandle<ConnectionHeaders>,
    model_rows: Vec<ModelRow>,
    cancel_button_mouse_state: MouseStateHandle,
    save_button_mouse_state: MouseStateHandle,
    add_model_button_mouse_state: MouseStateHandle,
    remove_endpoint_button: ViewHandle<ActionButton>,
    editing_index: Option<usize>,
    url_has_error: bool,
    /// API endpoint vs. CLI agent — drives the URL/Command relabel, whether the
    /// API-key field shows, and whether the URL is validated.
    kind: EndpointKind,
    /// The effort control: Default plus the levels the first model supports.
    effort_dropdown: ViewHandle<Dropdown<CustomEndpointModalAction>>,
    /// The manual **Effort levels** field.
    effort_levels_editor: ViewHandle<EditorView>,
    /// The connection the effort section resolves levels for. `None` hides it.
    effort_context: Option<EffortContext>,
    /// The effort choice to save. Kept as saved when the model doesn't support it, so
    /// switching back to a model that does restores it.
    effort_choice: Option<String>,
    /// The effort resolved for the fields as they stand.
    effort: EffortView,
    /// How effort is sent: the styles this connection's wire can use.
    effort_style_dropdown: ViewHandle<Dropdown<CustomEndpointModalAction>>,
    /// The styles the send-style control lists. Empty hides it (CLI agents).
    effort_styles: Vec<EffortStyleOption>,
    /// The chosen style's key; `None` is the connection's preset style.
    effort_style_choice: Option<String>,
    refresh_models_mouse_state: MouseStateHandle,
    /// When the edited connection's models were last discovered, or why that failed.
    discovery: DiscoveryView,
    /// A **Refresh models** request is running.
    refreshing_models: bool,
    /// The per-model inspector's model picker (GH100 invariant 15).
    inspect_dropdown: ViewHandle<Dropdown<CustomEndpointModalAction>>,
    /// The inspected model's **Send effort**.
    effort_control_dropdown: ViewHandle<Dropdown<CustomEndpointModalAction>>,
    /// The inspected model's **Send reasoning back**.
    reasoning_control_dropdown: ViewHandle<Dropdown<CustomEndpointModalAction>>,
    /// The model the inspector shows; `None` is the active (first) one.
    inspected_model: Option<String>,
    /// The models the inspector lists.
    inspectable_models: Vec<String>,
    /// The inspected model's levels, controls, notes and suggestions. Its `model` is
    /// empty when the inspector is hidden.
    inspected: ModelEffortView,
    /// The connection's **Default maximum output**.
    default_output_editor: ViewHandle<EditorView>,
    /// The output limit a new connection starts with, used while that field is empty.
    standard_output: u32,
    /// The inspected model's **Context window** and **Maximum output**.
    context_window_editor: ViewHandle<EditorView>,
    max_output_editor: ViewHandle<EditorView>,
    /// The model those two fields hold the limits of.
    limits_model: Option<String>,
    /// What's typed for each model whose limits were edited. Save writes them all;
    /// Cancel drops them.
    limit_drafts: BTreeMap<String, LimitText>,
    /// The two fields as they stand; `None` when they're hidden.
    limit_fields: Option<LimitFields>,
    /// The first listed model whose limits, typed or saved, can't work. Blocks Save.
    invalid_limits_model: Option<String>,
    /// The [`Self::limits_error`] as of the last [`Self::refresh_limits`].
    shown_limits_error: Option<String>,
    /// The fields scroll when the window is too short for them.
    scroll_state: ClippedScrollStateHandle,
    reset_default_output_mouse_state: MouseStateHandle,
    reset_window_mouse_state: MouseStateHandle,
    reset_output_mouse_state: MouseStateHandle,
    try_again_mouse_states: Vec<MouseStateHandle>,
    suggestion_mouse_states: Vec<MouseStateHandle>,
}

impl CustomEndpointModal {
    pub fn new(
        endpoint: Option<&CustomEndpoint>,
        editing_index: Option<usize>,
        ctx: &mut ViewContext<Self>,
    ) -> Self {
        // Editor text colors are snapshotted at construction via
        // `text_colors_override`, so refresh them whenever the theme changes.
        ctx.subscribe_to_model(&Appearance::handle(ctx), |me, _, event, ctx| {
            if let AppearanceEvent::ThemeChanged = event {
                me.update_editor_text_colors(ctx);
            }
        });
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));

        let endpoint_name_text_colors = text_colors.clone();
        let endpoint_name_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(endpoint_name_text_colors.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g. My Claude", ctx);
            if let Some(ep) = endpoint {
                editor.set_buffer_text(&ep.name, ctx);
            }
            editor
        });

        let endpoint_url_text_colors = text_colors.clone();
        let endpoint_url_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(endpoint_url_text_colors.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("Please include 'https://'", ctx);
            if let Some(ep) = endpoint {
                editor.set_buffer_text(&ep.url, ctx);
            }
            editor
        });

        let api_key_text_colors = text_colors.clone();
        let api_key_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                is_password: true,
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(api_key_text_colors.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g., sk-...", ctx);
            if let Some(ep) = endpoint {
                editor.set_buffer_text(&ep.api_key, ctx);
            }
            editor
        });

        let mut model_rows = Vec::new();
        if let Some(ep) = endpoint {
            for model in &ep.models {
                model_rows.push(Self::create_model_row(
                    Some(&model.name),
                    model.alias.as_deref(),
                    Some(model.config_key.clone()),
                    font_family,
                    &text_colors,
                    ctx,
                ));
            }
        }
        if model_rows.is_empty() {
            model_rows.push(Self::create_model_row(
                None,
                None,
                None,
                font_family,
                &text_colors,
                ctx,
            ));
        }

        ctx.subscribe_to_view(&endpoint_name_editor, |me, _, event, ctx| {
            me.handle_endpoint_name_event(event, ctx);
        });
        ctx.subscribe_to_view(&endpoint_url_editor, |me, _, event, ctx| {
            me.handle_endpoint_url_event(event, ctx);
        });
        // Validate initial URL (if any) so the error state is accurate on open.
        let initial_url = endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        let url_has_error = !initial_url.trim().is_empty() && validate_url(&initial_url).is_err();
        ctx.subscribe_to_view(&api_key_editor, |me, _, event, ctx| {
            me.handle_api_key_event(event, ctx);
        });
        for row in &model_rows {
            let name_editor = row.name_editor.clone();
            ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            let alias_editor = row.alias_editor.clone();
            ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
        }
        let headers = ctx.add_typed_action_view(ConnectionHeaders::new);
        ctx.subscribe_to_view(&headers, |me, _, event, ctx| match event {
            ConnectionHeadersEvent::FocusNext(editor) => me.focus_next_editor(editor, ctx),
            ConnectionHeadersEvent::FocusPrevious(editor) => me.focus_prev_editor(editor, ctx),
            ConnectionHeadersEvent::FocusInRow {
                editor,
                row_position_id,
            } => {
                ctx.focus(editor);
                me.scroll_state.scroll_to_position(ScrollTarget {
                    position_id: row_position_id.clone(),
                    mode: ScrollToPositionMode::TopIntoView,
                });
                ctx.notify();
            }
            ConnectionHeadersEvent::Escape => me.cancel(ctx),
        });
        let remove_endpoint_button = ctx.add_typed_action_view(|_| {
            ActionButton::new("Remove", DangerSecondaryTheme)
                .with_icon(Icon::Trash)
                .on_click(|ctx| {
                    ctx.dispatch_typed_action(CustomEndpointModalAction::RemoveEndpoint);
                })
        });

        let effort_dropdown = ctx.add_typed_action_view(|ctx| {
            let mut dropdown = Dropdown::new(ctx);
            dropdown.set_top_bar_max_width(EFFORT_DROPDOWN_WIDTH);
            dropdown.set_menu_width(EFFORT_DROPDOWN_WIDTH, ctx);
            dropdown
        });
        let effort_style_dropdown = ctx.add_typed_action_view(|ctx| {
            let mut dropdown = Dropdown::new(ctx);
            dropdown.set_top_bar_max_width(EFFORT_DROPDOWN_WIDTH);
            dropdown.set_menu_width(EFFORT_DROPDOWN_WIDTH, ctx);
            dropdown
        });
        let new_dropdown = |width, ctx: &mut ViewContext<Self>| {
            ctx.add_typed_action_view(move |ctx| {
                let mut dropdown = Dropdown::new(ctx);
                dropdown.set_top_bar_max_width(width);
                dropdown.set_menu_width(width, ctx);
                dropdown
            })
        };
        let inspect_dropdown = new_dropdown(MODEL_INPUT_WIDTH, ctx);
        let effort_control_dropdown = new_dropdown(EFFORT_DROPDOWN_WIDTH, ctx);
        let reasoning_control_dropdown = new_dropdown(EFFORT_DROPDOWN_WIDTH, ctx);
        let effort_levels_text_colors = text_colors.clone();
        let effort_levels_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(effort_levels_text_colors.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g. low, medium, high", ctx);
            editor
        });
        ctx.subscribe_to_view(&effort_levels_editor, |me, editor, event, ctx| {
            me.handle_effort_levels_event(&editor, event, ctx);
        });
        let [default_output_editor, context_window_editor, max_output_editor] = [(); 3].map(|()| {
            let limit_text_colors = text_colors.clone();
            let editor = ctx.add_typed_action_view(move |ctx| {
                let options = SingleLineEditorOptions {
                    text: TextOptions {
                        font_family_override: Some(font_family),
                        text_colors_override: Some(limit_text_colors),
                        ..Default::default()
                    },
                    propagate_and_no_op_vertical_navigation_keys:
                        PropagateAndNoOpNavigationKeys::Always,
                    ..Default::default()
                };
                EditorView::single_line(options, ctx)
            });
            ctx.subscribe_to_view(&editor, |me, editor, event, ctx| {
                me.handle_limit_event(&editor, event, ctx);
            });
            editor
        });
        // Shows what a refresh in the background finds while the editor is open.
        let _ = ctx.spawn_stream_local(
            crate::uncaged::watch_connections(),
            |me, (), ctx| {
                if me.effort_context.is_some() {
                    me.update_limits(ctx);
                }
            },
            |_, _| {},
        );

        Self {
            endpoint_name_editor,
            endpoint_url_editor,
            api_key_editor,
            headers,
            model_rows,
            cancel_button_mouse_state: Default::default(),
            save_button_mouse_state: Default::default(),
            add_model_button_mouse_state: Default::default(),
            remove_endpoint_button,
            editing_index,
            url_has_error,
            kind: EndpointKind::default(),
            effort_dropdown,
            effort_levels_editor,
            effort_context: None,
            effort_choice: None,
            effort: EffortView::default(),
            effort_style_dropdown,
            effort_styles: Vec::new(),
            effort_style_choice: None,
            refresh_models_mouse_state: Default::default(),
            discovery: DiscoveryView::default(),
            refreshing_models: false,
            inspect_dropdown,
            effort_control_dropdown,
            reasoning_control_dropdown,
            inspected_model: None,
            inspectable_models: Vec::new(),
            inspected: ModelEffortView::default(),
            default_output_editor,
            standard_output: 0,
            context_window_editor,
            max_output_editor,
            limits_model: None,
            limit_drafts: BTreeMap::new(),
            limit_fields: None,
            invalid_limits_model: None,
            shown_limits_error: None,
            scroll_state: Default::default(),
            reset_default_output_mouse_state: Default::default(),
            reset_window_mouse_state: Default::default(),
            reset_output_mouse_state: Default::default(),
            try_again_mouse_states: Vec::new(),
            suggestion_mouse_states: (0..2).map(|_| Default::default()).collect(),
        }
    }

    fn create_model_row(
        name: Option<&str>,
        alias: Option<&str>,
        config_key: Option<String>,
        font_family: FamilyId,
        text_colors: &crate::editor::TextColors,
        ctx: &mut ViewContext<Self>,
    ) -> ModelRow {
        let tc = text_colors.clone();
        let name_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(tc.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g., GLM-5-FP8", ctx);
            if let Some(n) = name {
                editor.set_buffer_text(n, ctx);
            }
            editor
        });

        let tc = text_colors.clone();
        let alias_editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(tc.clone()),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text("e.g., GLM-5", ctx);
            if let Some(a) = alias {
                editor.set_buffer_text(a, ctx);
            }
            editor
        });

        ModelRow {
            name_editor,
            alias_editor,
            remove_mouse_state: Default::default(),
            config_key,
        }
    }

    pub fn prefill(
        &mut self,
        endpoint: Option<&CustomEndpoint>,
        editing_index: Option<usize>,
        ctx: &mut ViewContext<Self>,
    ) {
        self.editing_index = editing_index;
        self.endpoint_name_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(endpoint.map(|e| e.name.as_str()).unwrap_or(""), ctx);
        });
        self.endpoint_url_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(endpoint.map(|e| e.url.as_str()).unwrap_or(""), ctx);
        });
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        self.url_has_error = !url.trim().is_empty() && validate_url(&url).is_err();
        self.api_key_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(endpoint.map(|e| e.api_key.as_str()).unwrap_or(""), ctx);
        });
        // Rebuild model rows
        // Old model row editors will be dropped with the modal body
        self.model_rows.clear();
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        if let Some(ep) = endpoint {
            for model in &ep.models {
                self.model_rows.push(Self::create_model_row(
                    Some(&model.name),
                    model.alias.as_deref(),
                    Some(model.config_key.clone()),
                    font_family,
                    &text_colors,
                    ctx,
                ));
            }
        }
        if self.model_rows.is_empty() {
            self.model_rows.push(Self::create_model_row(
                None,
                None,
                None,
                font_family,
                &text_colors,
                ctx,
            ));
        }
        for row in &self.model_rows {
            let name_editor = row.name_editor.clone();
            ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
            let alias_editor = row.alias_editor.clone();
            ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
                me.handle_model_editor_event(&editor, event, ctx);
            });
        }
    }

    /// Switch the form between API-endpoint and CLI-agent modes. Updates the
    /// URL/Command placeholder to match and clears any stale URL error (a
    /// command is never URL-validated). Call before `open`/`prefill`.
    pub fn set_kind(&mut self, kind: EndpointKind, ctx: &mut ViewContext<Self>) {
        self.kind = kind;
        let placeholder = match kind {
            EndpointKind::Api => "https://… (or http://localhost:…)",
            EndpointKind::Cli => "e.g. claude-code-acp --model opus",
        };
        self.endpoint_url_editor.update(ctx, |editor, ctx| {
            editor.set_placeholder_text(placeholder, ctx);
        });
        if kind == EndpointKind::Cli {
            self.url_has_error = false;
        }
        ctx.notify();
    }

    /// Show a connection's request headers, or hide them for `None`. Call after
    /// `prefill`.
    pub fn set_headers(&mut self, saved: Option<SavedHeaders>, ctx: &mut ViewContext<Self>) {
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        self.headers.update(ctx, |headers, ctx| {
            headers.load(saved, &url, ctx);
        });
        ctx.notify();
    }

    /// Show which header kept the connection from being saved. Returns false if it isn't
    /// one of the rows.
    pub fn show_header_failure(
        &mut self,
        failure: &HeaderFailure,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        self.headers
            .update(ctx, |headers, ctx| headers.show_failure(failure, ctx))
    }

    /// Show the effort section for an Uncaged connection, prefilled with its saved
    /// choice, manual levels and send style (`None` follows the preset). Call after
    /// `prefill`, so the levels shown match the prefilled model.
    pub fn set_effort(
        &mut self,
        context: EffortContext,
        choice: Option<String>,
        manual_levels: &[String],
        style: Option<String>,
        ctx: &mut ViewContext<Self>,
    ) {
        self.effort_styles = crate::uncaged::effort_styles(&context.preset, &context.wire);
        self.standard_output = crate::uncaged::preset_seed(&context.preset).default_max_output;
        let default_output =
            DefaultOutput::text_for(context.default_max_output, self.standard_output);
        let standard_output = format_tokens(self.standard_output);
        self.default_output_editor.update(ctx, |editor, ctx| {
            editor.set_placeholder_text(standard_output, ctx);
            // Nothing to undo, as in the two fields per model.
            editor.system_reset_buffer_text(&default_output, ctx);
        });
        self.discovery = context
            .connection_id
            .as_deref()
            .map(crate::uncaged::discovery)
            .unwrap_or_default();
        self.refreshing_models = false;
        self.limits_model = None;
        self.limit_drafts.clear();
        self.effort_context = Some(context);
        self.effort_choice = choice;
        self.effort_style_choice = style;
        let text = crate::uncaged::format_effort_levels(manual_levels);
        self.effort_levels_editor.update(ctx, |editor, ctx| {
            editor.set_buffer_text(&text, ctx);
        });
        self.refresh_effort_style(ctx);
        self.refresh_effort(ctx);
    }

    /// Rebuild the send-style control: each style the wire can use, the preset's
    /// marked, with the chosen one (else the preset's) selected.
    fn refresh_effort_style(&mut self, ctx: &mut ViewContext<Self>) {
        let items: Vec<DropdownItem<CustomEndpointModalAction>> = self
            .effort_styles
            .iter()
            .map(|option| {
                let label = if option.is_default {
                    format!("{} (default)", option.label)
                } else {
                    option.label.clone()
                };
                DropdownItem::new(
                    label,
                    CustomEndpointModalAction::SelectEffortStyle(option.key.clone()),
                )
            })
            .collect();
        let selected = self
            .effort_styles
            .iter()
            .position(|option| match &self.effort_style_choice {
                Some(key) => &option.key == key,
                None => option.is_default,
            })
            .or_else(|| {
                self.effort_styles
                    .iter()
                    .position(|option| option.is_default)
            })
            .unwrap_or(0);
        self.effort_style_dropdown.update(ctx, |dropdown, ctx| {
            dropdown.set_items(items, ctx);
            dropdown.set_selected_by_index(selected, ctx);
        });
    }

    /// A pick in **Send effort as**. That dropdown is still handling the click and
    /// already shows the pick, so it isn't rebuilt here: updating it from inside its
    /// own click panics with "Circular view update" (#98). The Effort dropdown is a
    /// separate view, and the style can change which levels it lists.
    fn select_effort_style(&mut self, key: String, ctx: &mut ViewContext<Self>) {
        self.effort_style_choice = Some(key);
        self.refresh_effort(ctx);
    }

    /// Re-resolve the effort section from the fields as they stand (model, URL, manual
    /// levels and choice), and rebuild the effort control's items and the per-model
    /// inspector's.
    fn refresh_effort(&mut self, ctx: &mut ViewContext<Self>) {
        self.resolve_effort(true, ctx);
        self.resolve_inspector(true, true, ctx);
    }

    /// The models the inspector lists: the Model rows as typed, then the connection's
    /// preset and discovered models, the active (first) one first. A new connection has
    /// discovered none.
    fn inspectable_models(&self, context: &EffortContext, ctx: &ViewContext<Self>) -> Vec<String> {
        let mut models: Vec<String> = Vec::new();
        let rows = self
            .model_rows
            .iter()
            .map(|row| row.name_editor.as_ref(ctx).buffer_text(ctx));
        let known = match &context.connection_id {
            Some(id) => crate::uncaged::connections()
                .into_iter()
                .find(|conn| conn.id == *id)
                .map(|conn| conn.models)
                .unwrap_or_default(),
            None => crate::uncaged::preset_seed(&context.preset).models,
        };
        for model in rows.chain(known) {
            let model = model.trim().to_string();
            if !model.is_empty() && !models.contains(&model) {
                models.push(model);
            }
        }
        models
    }

    /// Re-resolve the per-model inspector (GH100 invariant 15): the inspected model's
    /// levels, controls, notes and suggestions. It only inspects: it never touches the
    /// Effort dropdown, the effort choice or the model requests use. A dropdown is
    /// rebuilt only when it isn't the one handling the click (#98, #99):
    /// `rebuild_selector` for the model picker, `rebuild_controls` for the two controls.
    /// The models stay those the picker lists: discovery can drop one that is then picked.
    fn resolve_inspector(
        &mut self,
        rebuild_selector: bool,
        rebuild_controls: bool,
        ctx: &mut ViewContext<Self>,
    ) {
        if rebuild_selector {
            // A CLI agent picks its own models and limits.
            self.inspectable_models = match (&self.effort_context, self.kind) {
                (Some(context), EndpointKind::Api) => self.inspectable_models(context, ctx),
                (None, _) | (_, EndpointKind::Cli) => Vec::new(),
            };
        }
        let models = self.inspectable_models.clone();
        let Some(active) = models.first().cloned() else {
            self.inspected = ModelEffortView::default();
            self.refresh_limits(ctx);
            return;
        };
        let model = self
            .inspected_model
            .clone()
            .filter(|model| models.contains(model))
            .unwrap_or(active);
        // Records and controls belong to a saved connection.
        self.inspected = self
            .refreshable_connection()
            .map(|id| crate::uncaged::model_effort(id, &model))
            .unwrap_or_default();
        self.inspected.model = model.clone();
        self.refresh_limits(ctx);
        // One **Try again** button per rejection shown, each with a handle kept across
        // renders.
        let rejections = self
            .inspected
            .notes
            .iter()
            .filter(|note| note.try_again.is_some())
            .count();
        if self.try_again_mouse_states.len() < rejections {
            self.try_again_mouse_states
                .resize_with(rejections, Default::default);
        }
        if rebuild_selector {
            let selected = models.iter().position(|m| *m == model).unwrap_or(0);
            let items: Vec<DropdownItem<CustomEndpointModalAction>> = models
                .iter()
                .map(|m| {
                    DropdownItem::new(
                        m.clone(),
                        CustomEndpointModalAction::InspectModel(m.clone()),
                    )
                })
                .collect();
            self.inspect_dropdown.update(ctx, |dropdown, ctx| {
                dropdown.set_items(items, ctx);
                dropdown.set_selected_by_index(selected, ctx);
            });
        }
        if rebuild_controls {
            let control_items = |subject| -> Vec<DropdownItem<CustomEndpointModalAction>> {
                [("Auto", false), ("Don't send", true)]
                    .into_iter()
                    .map(|(label, dont_send)| {
                        DropdownItem::new(
                            label,
                            CustomEndpointModalAction::SetModelControl { subject, dont_send },
                        )
                    })
                    .collect()
            };
            for (dropdown, subject, dont_send) in [
                (
                    self.effort_control_dropdown.clone(),
                    EffortSubject::Effort,
                    self.inspected.dont_send_effort,
                ),
                (
                    self.reasoning_control_dropdown.clone(),
                    EffortSubject::Reasoning,
                    self.inspected.dont_send_reasoning,
                ),
            ] {
                let items = control_items(subject);
                dropdown.update(ctx, |dropdown, ctx| {
                    dropdown.set_items(items, ctx);
                    dropdown.set_selected_by_index(usize::from(dont_send), ctx);
                });
            }
        }
        ctx.notify();
    }

    /// The limits saved for `model`, as its fields show them.
    fn saved_limit_text(&self, model: &str) -> LimitText {
        self.effort_context
            .as_ref()
            .and_then(|context| context.model_limits.get(model))
            .copied()
            .unwrap_or_default()
            .into()
    }

    /// The connection's **Default maximum output** as typed.
    fn default_output(&self, ctx: &AppContext) -> DefaultOutput {
        let text = self.default_output_editor.as_ref(ctx).buffer_text(ctx);
        DefaultOutput::new(&text, self.standard_output)
    }

    /// `model`'s limits as typed (else as saved), against what requests would send with
    /// the rest of the editor as it stands.
    fn limit_fields_for(&self, model: &str, ctx: &AppContext) -> Option<LimitFields> {
        let context = self.effort_context.as_ref()?;
        let text = self
            .limit_drafts
            .get(model)
            .cloned()
            .unwrap_or_else(|| self.saved_limit_text(model));
        let known = crate::uncaged::known_limits(
            context.connection_id.as_deref(),
            &context.preset,
            &context.wire,
            &self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx),
            model,
            self.effort_choice.as_deref(),
            &crate::uncaged::parse_effort_levels(
                &self.effort_levels_editor.as_ref(ctx).buffer_text(ctx),
            ),
            self.effort_style_choice.as_deref(),
        );
        // While the default can't be read, that's what has to be fixed, not these.
        let default_output = self
            .default_output(ctx)
            .tokens()
            .unwrap_or(context.default_max_output);
        Some(LimitFields::new(&text, default_output, known))
    }

    /// The edited models Save writes: those the inspector still lists. Limits typed for a
    /// model name that was then corrected are dropped.
    fn edited_limits(&self) -> impl Iterator<Item = &String> {
        self.limit_drafts
            .keys()
            .filter(|model| self.inspectable_models.contains(model))
    }

    /// The first listed model whose limits, typed or saved, can't work with the rest of
    /// the editor as it stands. Saved ones count too: a change of effort can raise the
    /// output past a window that had room for it.
    fn first_invalid_limits(&self, ctx: &AppContext) -> Option<String> {
        let saved = &self.effort_context.as_ref()?.model_limits;
        self.inspectable_models
            .iter()
            .filter(|model| self.limit_drafts.contains_key(*model) || saved.contains_key(*model))
            .find(|model| {
                self.limit_fields_for(model, ctx)
                    .is_some_and(|fields| fields.limits().is_none())
            })
            .cloned()
    }

    /// [`Self::update_limits`] after something the user did, keeping the field being typed
    /// in in view.
    fn refresh_limits(&mut self, ctx: &mut ViewContext<Self>) {
        self.update_limits(ctx);
        // The error takes its room from the fields, which can push the one being typed in
        // out of view, where typing doesn't reach it.
        let error = self.limits_error(ctx);
        if self.shown_limits_error != error {
            self.shown_limits_error = error;
            let editors = self.editors(ctx);
            if let Some(editor) = editors.into_iter().find(|editor| editor.is_focused(ctx)) {
                self.scroll_to_field(editor);
            }
        }
    }

    /// Show the inspected model's limits in the two fields, and check every model's that
    /// has any. Doesn't scroll: what's found in the background mustn't move the fields
    /// while they're being read.
    fn update_limits(&mut self, ctx: &mut ViewContext<Self>) {
        let model = Some(self.inspected.model.clone()).filter(|model| !model.is_empty());
        if self.limits_model != model {
            self.limits_model = model.clone();
            let text = model
                .as_ref()
                .map(|model| {
                    self.limit_drafts
                        .get(model)
                        .cloned()
                        .unwrap_or_else(|| self.saved_limit_text(model))
                })
                .unwrap_or_default();
            for (editor, text) in [
                (&self.context_window_editor, &text.window),
                (&self.max_output_editor, &text.output),
            ] {
                editor.update(ctx, |editor, ctx| {
                    // Leaves nothing to undo: not another model's limit, nor an empty
                    // field.
                    editor.system_reset_buffer_text(text, ctx);
                });
            }
        }
        self.limit_fields = model.and_then(|model| self.limit_fields_for(&model, ctx));
        if let Some(fields) = self.limit_fields {
            // What an empty field stands for.
            let window = fields
                .detected_window()
                .map_or_else(|| "Unknown".to_string(), format_tokens);
            self.context_window_editor
                .update(ctx, |editor, ctx| editor.set_placeholder_text(window, ctx));
            if let Some(output) = self.default_output(ctx).tokens() {
                self.max_output_editor.update(ctx, |editor, ctx| {
                    editor.set_placeholder_text(format_tokens(output), ctx)
                });
            }
        }
        self.invalid_limits_model = self.first_invalid_limits(ctx);
        ctx.notify();
    }

    /// Keep what the two fields now say as the inspected model's draft.
    fn limits_edited(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(model) = self.limits_model.clone() else {
            // Only the connection's default shows.
            self.refresh_limits(ctx);
            return;
        };
        let text = LimitText {
            window: self.context_window_editor.as_ref(ctx).buffer_text(ctx),
            output: self.max_output_editor.as_ref(ctx).buffer_text(ctx),
        };
        if text == self.saved_limit_text(&model) {
            self.limit_drafts.remove(&model);
        } else {
            self.limit_drafts.insert(model, text);
        }
        self.refresh_limits(ctx);
    }

    fn reset_limit(&mut self, field: LimitField, ctx: &mut ViewContext<Self>) {
        let editor = match field {
            LimitField::DefaultOutput => &self.default_output_editor,
            LimitField::ContextWindow => &self.context_window_editor,
            LimitField::MaxOutput => &self.max_output_editor,
        };
        editor.update(ctx, |editor, ctx| editor.set_buffer_text("", ctx));
        self.limits_edited(ctx);
    }

    /// Set the inspected model's control, saved on the connection right away, like
    /// **Refresh models**. `from_its_dropdown`: the control's own dropdown is handling
    /// the click and already shows the pick.
    fn set_model_control(
        &mut self,
        subject: EffortSubject,
        dont_send: bool,
        from_its_dropdown: bool,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some(id) = self.refreshable_connection().map(str::to_string) else {
            return;
        };
        let model = self.inspected.model.clone();
        if let Err(err) = crate::uncaged::set_model_control(&id, &model, subject, dont_send) {
            log::info!("Uncaged: couldn't change {model}'s control: {err}");
        }
        // The effort note says when the current model's **Don't send** is set.
        self.resolve_effort(false, ctx);
        self.resolve_inspector(false, !from_its_dropdown, ctx);
    }

    /// **Try again** on the inspected model's rejection `key`.
    fn try_again(&mut self, key: &str, ctx: &mut ViewContext<Self>) {
        let Some(id) = self.refreshable_connection().map(str::to_string) else {
            return;
        };
        if let Err(err) = crate::uncaged::try_again(&id, &self.inspected.model, key) {
            log::info!("Uncaged: couldn't forget the rejection: {err}");
        }
        self.resolve_effort(false, ctx);
        self.resolve_inspector(false, false, ctx);
    }

    /// [`Self::refresh_effort`], rebuilding the Effort dropdown only when
    /// `rebuild_dropdown` is set. A pick in that dropdown leaves it alone: it's still
    /// handling the click and already shows the pick (#98).
    fn resolve_effort(&mut self, rebuild_dropdown: bool, ctx: &mut ViewContext<Self>) {
        let Some(context) = &self.effort_context else {
            return;
        };
        let model = self
            .model_rows
            .first()
            .map(|row| row.name_editor.as_ref(ctx).buffer_text(ctx))
            .unwrap_or_default();
        let base_url = match self.kind {
            EndpointKind::Api => self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx),
            EndpointKind::Cli => String::new(),
        };
        let manual = crate::uncaged::parse_effort_levels(
            &self.effort_levels_editor.as_ref(ctx).buffer_text(ctx),
        );
        let effort = crate::uncaged::effort_view(
            context.connection_id.as_deref(),
            &context.preset,
            &context.wire,
            &base_url,
            &model,
            self.effort_choice.as_deref(),
            &manual,
            self.effort_style_choice.as_deref(),
        );
        let items: Vec<DropdownItem<CustomEndpointModalAction>> =
            std::iter::once(DropdownItem::new(
                DEFAULT_EFFORT_LABEL,
                CustomEndpointModalAction::SelectEffort(None),
            ))
            .chain(effort.levels.iter().map(|(value, label)| {
                DropdownItem::new(
                    label.clone(),
                    CustomEndpointModalAction::SelectEffort(Some(value.clone())),
                )
            }))
            .collect();
        // The control shows the level that's sent; a stepped-down choice is explained
        // under it.
        let selected = effort
            .effective
            .as_ref()
            .and_then(|effective| {
                effort
                    .levels
                    .iter()
                    .position(|(value, _)| value == effective)
            })
            .map_or(0, |index| index + 1);
        if rebuild_dropdown {
            self.effort_dropdown.update(ctx, |dropdown, ctx| {
                dropdown.set_items(items, ctx);
                dropdown.set_selected_by_index(selected, ctx);
            });
        }
        self.effort = effort;
        ctx.notify();
    }

    /// A pick in the Effort dropdown. The items don't depend on the choice, and a level
    /// picked from the list is always one the model supports, so the dropdown already
    /// shows the right selection; only the state and the note under it change (#98).
    fn select_effort(&mut self, effort: Option<String>, ctx: &mut ViewContext<Self>) {
        self.effort_choice = effort;
        self.resolve_effort(false, ctx);
        // A level can raise the output limit.
        self.refresh_limits(ctx);
    }

    /// The saved connection whose models **Refresh models** asks for, if the editor is
    /// open on one that has an API to ask (a CLI agent picks its own models).
    fn refreshable_connection(&self) -> Option<&str> {
        if self.kind != EndpointKind::Api {
            return None;
        }
        self.effort_context
            .as_ref()?
            .connection_id
            .as_deref()
            .filter(|id| !id.is_empty())
    }

    /// Ask the saved connection's provider for its models and levels, off the UI thread,
    /// then show the outcome and the levels it found.
    fn refresh_models(&mut self, ctx: &mut ViewContext<Self>) {
        if self.refreshing_models {
            return;
        }
        let Some(id) = self.refreshable_connection().map(str::to_string) else {
            return;
        };
        self.refreshing_models = true;
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::uncaged::refresh_models(&id));
        });
        ctx.spawn(rx, |me, result, ctx| {
            if let Ok(Err(err)) = result {
                log::info!("Uncaged: couldn't refresh models: {err}");
            }
            me.models_refreshed(ctx);
        });
        ctx.notify();
    }

    /// Show what **Refresh models** found.
    fn models_refreshed(&mut self, ctx: &mut ViewContext<Self>) {
        self.refreshing_models = false;
        // The editor may have moved to another connection meanwhile; show its state.
        self.discovery = self
            .refreshable_connection()
            .map(crate::uncaged::discovery)
            .unwrap_or_default();
        let shown = self.inspected.model.clone();
        self.refresh_effort(ctx);
        if self.inspected.model != shown {
            // What's being typed or picked is for a model that's gone, not for the one
            // now shown in its place.
            for dropdown in [
                &self.inspect_dropdown,
                &self.effort_control_dropdown,
                &self.reasoning_control_dropdown,
            ] {
                dropdown.update(ctx, |dropdown, ctx| dropdown.close(ctx));
            }
            if [&self.context_window_editor, &self.max_output_editor]
                .iter()
                .any(|editor| editor.is_focused(ctx))
            {
                ctx.focus_self();
            }
        }
        ctx.notify();
    }

    /// The line beside **Refresh models**: when the models were last refreshed, and the
    /// failure if the latest refresh failed.
    fn discovery_note(&self) -> String {
        if self.refreshing_models {
            return "Refreshing models…".to_string();
        }
        self.discovery.describe(crate::uncaged::unix_now())
    }

    /// One of the token limits: its field, and where the value comes
    /// from, with **Reset** once it's set.
    fn render_limit(
        &self,
        label: Box<dyn Element>,
        field: LimitField,
        note: LimitNote,
        has_error: bool,
        appearance: &Appearance,
    ) -> Box<dyn Element> {
        let theme = appearance.theme();
        let (editor, reset_mouse_state) = match field {
            LimitField::DefaultOutput => (
                &self.default_output_editor,
                &self.reset_default_output_mouse_state,
            ),
            LimitField::ContextWindow => {
                (&self.context_window_editor, &self.reset_window_mouse_state)
            }
            LimitField::MaxOutput => (&self.max_output_editor, &self.reset_output_mouse_state),
        };
        let border_fill = if has_error {
            theme.ui_error_color().into()
        } else {
            theme.outline()
        };
        let input = Container::new(render_input(editor, MODEL_INPUT_WIDTH, appearance))
            .with_border(Border::all(1.).with_border_fill(border_fill))
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
                uncaged_core::ui::radius::SMALL,
            )))
            .with_margin_bottom(4.)
            .finish();
        let note_color = if note.is_error {
            theme.ui_error_color()
        } else {
            theme.nonactive_ui_text_color().into()
        };
        let mut note_row = Flex::row()
            .with_cross_axis_alignment(CrossAxisAlignment::Start)
            .with_spacing(6.)
            .with_child(
                Shrinkable::new(
                    1.,
                    Text::new(note.text, appearance.ui_font_family(), LABEL_FONT_SIZE)
                        .with_color(note_color)
                        .soft_wrap(true)
                        .finish(),
                )
                .finish(),
            );
        if note.can_reset {
            note_row.add_child(
                appearance
                    .ui_builder()
                    .link(
                        "Reset".to_string(),
                        None,
                        Some(Box::new(move |ctx| {
                            ctx.dispatch_typed_action(CustomEndpointModalAction::ResetLimit(field));
                        })),
                        reset_mouse_state.clone(),
                    )
                    .soft_wrap(false)
                    .with_style(UiComponentStyles {
                        font_size: Some(LABEL_FONT_SIZE),
                        ..Default::default()
                    })
                    .build()
                    .finish(),
            );
        }
        ConstrainedBox::new(
            Flex::column()
                .with_child(Container::new(label).with_margin_bottom(4.).finish())
                .with_child(input)
                .with_child(note_row.finish())
                .finish(),
        )
        .with_width(MODEL_INPUT_WIDTH)
        .finish()
    }

    /// The window as a bar: what's left for the conversation, and what's held back for
    /// the reply.
    fn render_budget(budget: Budget, appearance: &Appearance) -> Box<dyn Element> {
        let theme = appearance.theme();
        let Budget {
            conversation,
            reply,
        } = budget;
        let width = INPUT_WIDTH - BUDGET_BAR_GAP;
        let share = f64::from(reply) / (f64::from(reply) + f64::from(conversation));
        let reply_width =
            (width * share as f32).clamp(BUDGET_BAR_MIN_PART, width - BUDGET_BAR_MIN_PART);
        let part = |width: f32, fill| {
            ConstrainedBox::new(
                Rect::new()
                    .with_background(fill)
                    .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
                        uncaged_core::ui::radius::SMALL,
                    )))
                    .finish(),
            )
            .with_width(width)
            .with_height(BUDGET_BAR_HEIGHT)
            .finish()
        };
        let caption = |text: String| {
            Text::new(text, appearance.ui_font_family(), LABEL_FONT_SIZE)
                .with_color(theme.nonactive_ui_text_color().into())
                .finish()
        };
        let bar = Flex::row()
            .with_spacing(BUDGET_BAR_GAP)
            .with_child(part(
                width - reply_width,
                internal_colors::fg_overlay_4(theme),
            ))
            .with_child(part(reply_width, internal_colors::fg_overlay_5(theme)))
            .finish();
        let captions = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_child(caption(format!(
                "{} for the conversation",
                format_tokens(conversation)
            )))
            .with_child(Expanded::new(1., Empty::new().finish()).finish())
            .with_child(caption(format!(
                "{} held for the reply",
                format_tokens(reply)
            )))
            .finish();
        ConstrainedBox::new(
            Flex::column()
                .with_child(Container::new(bar).with_margin_bottom(4.).finish())
                .with_child(captions)
                .finish(),
        )
        .with_width(INPUT_WIDTH)
        .finish()
    }

    /// The per-model inspector, below the connection-wide effort settings: a model
    /// picker, that model's token limits and levels, its **Send effort** and **Send reasoning back**, what
    /// keeps either out (each rejection with **Try again**), and any **Don't send**
    /// suggestion (GH100 invariants 14–16). A connection that isn't saved yet has only
    /// the picker and the limits.
    fn render_model_inspector(
        &self,
        column: &mut Flex,
        appearance: &Appearance,
        label: impl Fn(&'static str) -> Box<dyn Element>,
    ) {
        let theme = appearance.theme();
        let note = |text: String, margin: f32| {
            Container::new(
                ConstrainedBox::new(
                    Text::new(text, appearance.ui_font_family(), LABEL_FONT_SIZE)
                        .with_color(theme.nonactive_ui_text_color().into())
                        .soft_wrap(true)
                        .finish(),
                )
                .with_width(INPUT_WIDTH)
                .finish(),
            )
            .with_margin_bottom(margin)
            .finish()
        };
        let button =
            |text: String, mouse_state: MouseStateHandle, action: CustomEndpointModalAction| {
                Container::new(
                    appearance
                        .ui_builder()
                        .button(ButtonVariant::Secondary, mouse_state)
                        .with_text_label(text)
                        .with_style(UiComponentStyles {
                            font_size: Some(12.),
                            padding: Some(Coords::uniform(4.).left(8.).right(8.)),
                            ..Default::default()
                        })
                        .build()
                        .on_click(move |ctx, _, _| ctx.dispatch_typed_action(action.clone()))
                        .finish(),
                )
                .with_margin_bottom(12.)
                .finish()
            };
        let inspected = &self.inspected;

        column.add_child(
            Container::new(label("Per model"))
                .with_margin_bottom(4.)
                .finish(),
        );
        column.add_child(note(
            "Settings for one model on this connection. Choosing a model here doesn't change \
             the one you're using."
                .to_string(),
            4.,
        ));
        column.add_child(
            Container::new(
                ConstrainedBox::new(ChildView::new(&self.inspect_dropdown).finish())
                    .with_width(MODEL_INPUT_WIDTH)
                    .finish(),
            )
            .with_margin_bottom(12.)
            .finish(),
        );

        if let Some(fields) = &self.limit_fields {
            let conflict = fields.conflict();
            let mut limits = Flex::row()
                .with_cross_axis_alignment(CrossAxisAlignment::Start)
                .with_spacing(MODEL_ROW_SPACING);
            for (title, field, note) in [
                (
                    "Context window",
                    LimitField::ContextWindow,
                    fields.window_note(),
                ),
                (
                    "Maximum output",
                    LimitField::MaxOutput,
                    fields.output_note(),
                ),
            ] {
                let has_error = note.is_error || conflict.is_some();
                limits.add_child(self.render_limit(
                    label(title),
                    field,
                    note,
                    has_error,
                    appearance,
                ));
            }
            column.add_child(
                Container::new(limits.finish())
                    .with_margin_bottom(12.)
                    .finish(),
            );
            // A conflict is explained beside Save, which it turns off.
            if let Some(budget) = fields.budget() {
                column.add_child(
                    Container::new(Self::render_budget(budget, appearance))
                        .with_margin_bottom(16.)
                        .finish(),
                );
            }
        }
        if self.refreshable_connection().is_none() {
            return;
        }

        let levels = if inspected.levels.is_empty() {
            "No known effort levels.".to_string()
        } else {
            format!("Levels: {}.", inspected.levels.join(", "))
        };
        column.add_child(note(levels, 12.));

        let mut controls = Flex::row().with_cross_axis_alignment(CrossAxisAlignment::Start);
        for (title, dropdown) in [
            ("Send effort", &self.effort_control_dropdown),
            ("Send reasoning back", &self.reasoning_control_dropdown),
        ] {
            controls.add_child(
                Container::new(
                    Flex::column()
                        .with_child(Container::new(label(title)).with_margin_bottom(4.).finish())
                        .with_child(
                            ConstrainedBox::new(ChildView::new(dropdown).finish())
                                .with_width(EFFORT_DROPDOWN_WIDTH)
                                .finish(),
                        )
                        .finish(),
                )
                .with_margin_right(MODEL_ROW_SPACING)
                .finish(),
            );
        }
        column.add_child(
            Container::new(controls.finish())
                .with_margin_bottom(12.)
                .finish(),
        );

        let mut try_again_mouse_states = self.try_again_mouse_states.iter();
        for withheld in &inspected.notes {
            let try_again = withheld
                .try_again
                .as_ref()
                .and_then(|key| Some((key.clone(), try_again_mouse_states.next()?.clone())));
            column.add_child(note(
                withheld.text.clone(),
                if try_again.is_some() { 4. } else { 12. },
            ));
            if let Some((key, mouse_state)) = try_again {
                column.add_child(button(
                    "Try again".to_string(),
                    mouse_state,
                    CustomEndpointModalAction::TryAgain(key),
                ));
            }
        }
        for (suggestion, mouse_state) in inspected
            .suggestions
            .iter()
            .zip(&self.suggestion_mouse_states)
        {
            column.add_child(note(suggestion.text.clone(), 4.));
            column.add_child(button(
                suggestion.action_label.clone(),
                mouse_state.clone(),
                CustomEndpointModalAction::ApplySuggestion(suggestion.subject),
            ));
        }
    }

    /// Why the token limits keep Save off, if they do: the shown model's reason first,
    /// since its fields are the ones marked.
    fn limits_error(&self, app: &AppContext) -> Option<String> {
        if self.has_default_output() && self.default_output(app).tokens().is_none() {
            return Some("Fix the default maximum output before you save.".to_string());
        }
        let model = self.invalid_limits_model.as_ref()?;
        let shown = self.limit_fields.as_ref();
        if let Some(fields) = shown.filter(|fields| fields.limits().is_none()) {
            return Some(fields.conflict().unwrap_or_else(|| {
                "Fix the token limits under Per model before you save.".to_string()
            }));
        }
        Some(format!(
            "The token limits for {model} need fixing before you can save. Choose it under Per \
             model."
        ))
    }

    fn render_error(text: String, appearance: &Appearance) -> Box<dyn Element> {
        Container::new(
            ConstrainedBox::new(
                Text::new(text, appearance.ui_font_family(), LABEL_FONT_SIZE)
                    .with_color(appearance.theme().ui_error_color())
                    .soft_wrap(true)
                    .finish(),
            )
            .with_width(INPUT_WIDTH)
            .finish(),
        )
        .with_margin_bottom(16.)
        .finish()
    }

    /// The note under the effort control: why a choice isn't sent as chosen, how to add
    /// levels, or what changing effort costs.
    fn effort_note(&self) -> String {
        let effort = &self.effort;
        if effort.never_sent {
            return "Never sent: this connection is set below to send no effort parameter, \
                    so requests go out at the provider's default."
                .to_string();
        }
        if effort.dont_send {
            return format!(
                "{} is set for this model, so requests go out at the provider's default.",
                crate::uncaged::DONT_SEND_EFFORT_LABEL
            );
        }
        if effort.rejected {
            return format!(
                "This model {}: the server rejected every way of sending a level, so \
                 requests go without one. See below, or Refresh models to clear it.",
                crate::uncaged::EFFORT_UNSUPPORTED_LABEL
            );
        }
        if effort.levels.is_empty() {
            return "This model has no known effort levels. Add them under Effort levels to choose one."
                .to_string();
        }
        let cache = "Changing effort can make the next request miss the provider's prompt cache.";
        let unsent = effort.unsent.as_ref().map(|unsent| {
            let level = effort.label_of(Some(unsent.level()));
            match unsent {
                Unsent::HeldBySwitch(_) => format!(
                    "This model takes {level} only with thinking, which Uncaged doesn't send \
                     yet, so requests go out at the provider's default."
                ),
                Unsent::Rejected(_) => format!(
                    "The server rejected every way of sending {level} to this model, so \
                     requests go out at the provider's default. See below, or choose another \
                     level."
                ),
                Unsent::NotTaken(_) => format!(
                    "This model can't take {level}, so requests go out at the provider's \
                     default. Choose another level."
                ),
            }
        });
        if let Some(unsent) = unsent {
            return if effort.adjusted {
                format!(
                    "This model doesn't support {}. {unsent} Your choice is kept for models \
                     that do. {cache}",
                    effort.saved_label
                )
            } else {
                format!("{unsent} {cache}")
            };
        }
        if effort.adjusted {
            let sent = match &effort.effective {
                Some(_) => format!("{} is sent instead", effort.effective_label),
                None => "nothing is sent".to_string(),
            };
            format!(
                "This model doesn't support {}, so {sent}. Your choice is kept for models that do. {cache}",
                effort.saved_label
            )
        } else {
            cache.to_string()
        }
    }

    fn handle_effort_levels_event(
        &mut self,
        editor: &ViewHandle<EditorView>,
        event: &EditorEvent,
        ctx: &mut ViewContext<Self>,
    ) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) | EditorEvent::Enter => {
                self.focus_next_editor(editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_prev_editor(editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                self.refresh_effort(ctx);
                ctx.notify();
            }
            _ => {}
        }
    }

    fn handle_limit_event(
        &mut self,
        editor: &ViewHandle<EditorView>,
        event: &EditorEvent,
        ctx: &mut ViewContext<Self>,
    ) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) | EditorEvent::Enter => {
                self.focus_next_editor(editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_prev_editor(editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                self.limits_edited(ctx);
            }
            _ => {}
        }
    }

    pub fn on_open(&mut self, ctx: &mut ViewContext<Self>) {
        self.scroll_state.scroll_to(Pixels::zero());
        // Also replaces a scroll to the field that had the focus before.
        self.focus_field(&self.endpoint_name_editor, ctx);
    }

    pub fn on_close(&mut self, ctx: &mut ViewContext<Self>) {
        self.endpoint_name_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        self.endpoint_url_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        self.api_key_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        for row in &self.model_rows {
            row.name_editor.update(ctx, |editor, ctx| {
                editor.clear_buffer_and_reset_undo_stack(ctx);
            });
            row.alias_editor.update(ctx, |editor, ctx| {
                editor.clear_buffer_and_reset_undo_stack(ctx);
            });
        }
        self.effort_levels_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        self.effort_context = None;
        self.effort_choice = None;
        self.effort = EffortView::default();
        self.effort_styles = Vec::new();
        self.effort_style_choice = None;
        self.discovery = DiscoveryView::default();
        self.refreshing_models = false;
        self.inspected_model = None;
        self.inspectable_models = Vec::new();
        self.inspected = ModelEffortView::default();
        self.limit_drafts.clear();
        self.default_output_editor.update(ctx, |editor, ctx| {
            editor.clear_buffer_and_reset_undo_stack(ctx);
        });
        // Empties the two fields.
        self.refresh_limits(ctx);
        self.set_headers(None, ctx);
    }

    /// Re-applies theme-derived text colors to every editor in the modal.
    /// Called on appearance changes since editors only snapshot their text
    /// colors at construction.
    fn update_editor_text_colors(&mut self, ctx: &mut ViewContext<Self>) {
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        let mut editors = vec![
            self.endpoint_name_editor.clone(),
            self.endpoint_url_editor.clone(),
            self.api_key_editor.clone(),
        ];
        for row in &self.model_rows {
            editors.push(row.name_editor.clone());
            editors.push(row.alias_editor.clone());
        }
        editors.push(self.effort_levels_editor.clone());
        editors.push(self.default_output_editor.clone());
        editors.push(self.context_window_editor.clone());
        editors.push(self.max_output_editor.clone());
        for editor in editors {
            let colors = text_colors.clone();
            editor.update(ctx, move |editor, ctx| {
                editor.set_text_colors(colors, ctx);
            });
        }
    }

    fn save(&mut self, ctx: &mut ViewContext<Self>) {
        // A CLI command is not a URL — never validate it or block Save on it.
        if self.kind == EndpointKind::Api {
            self.validate_url_field(ctx);
        }
        // Discovery may have finished since the last edit, and changed what fits.
        self.refresh_limits(ctx);
        if !self.is_valid(ctx) {
            return;
        }
        let name = self.endpoint_name_editor.as_ref(ctx).buffer_text(ctx);
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        let api_key = self.api_key_editor.as_ref(ctx).buffer_text(ctx);
        let models: Vec<(String, Option<String>, Option<String>)> = self
            .model_rows
            .iter()
            .map(|row| {
                let name = row.name_editor.as_ref(ctx).buffer_text(ctx);
                let alias = row.alias_editor.as_ref(ctx).buffer_text(ctx);
                let alias_opt = if alias.trim().is_empty() {
                    None
                } else {
                    Some(alias)
                };
                (name, alias_opt, row.config_key.clone())
            })
            .filter(|(name, _, _)| !name.trim().is_empty())
            .collect();
        let effort = EffortChoice {
            effort: self.effort_choice.clone(),
            levels: crate::uncaged::parse_effort_levels(
                &self.effort_levels_editor.as_ref(ctx).buffer_text(ctx),
            ),
            style: self.effort_style_choice.clone(),
        };
        let default_max_output = self
            .has_default_output()
            .then(|| self.default_output(ctx).tokens())
            .flatten();
        let limits: Option<BTreeMap<String, ModelLimits>> = self
            .edited_limits()
            .map(|model| {
                let limits = self.limit_fields_for(model, ctx)?.limits()?;
                Some((model.clone(), limits))
            })
            .collect();
        // Never save without limits that were typed.
        let Some(limits) = limits else {
            self.refresh_limits(ctx);
            return;
        };
        let headers = self.headers.as_ref(ctx).edits(ctx);
        if let Some(index) = self.editing_index {
            ctx.emit(CustomEndpointModalEvent::SaveEndpoint {
                index,
                name,
                url,
                api_key,
                models,
                effort,
                default_max_output,
                limits,
                headers,
            });
        } else {
            ctx.emit(CustomEndpointModalEvent::AddEndpoint {
                name,
                url,
                api_key,
                models,
                effort,
                default_max_output,
                limits,
                headers,
            });
        }
    }

    fn cancel(&mut self, ctx: &mut ViewContext<Self>) {
        ctx.emit(CustomEndpointModalEvent::Close);
    }

    fn add_model(&mut self, ctx: &mut ViewContext<Self>) {
        let font_family = Appearance::as_ref(ctx).ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        let row = Self::create_model_row(None, None, None, font_family, &text_colors, ctx);
        // Subscribe to the new editors
        let name_editor = row.name_editor.clone();
        ctx.subscribe_to_view(&name_editor, |me, editor, event, ctx| {
            me.handle_model_editor_event(&editor, event, ctx);
        });
        let alias_editor = row.alias_editor.clone();
        ctx.subscribe_to_view(&alias_editor, |me, editor, event, ctx| {
            me.handle_model_editor_event(&editor, event, ctx);
        });
        self.model_rows.push(row);
        ctx.notify();
    }

    fn remove_model(&mut self, index: usize, ctx: &mut ViewContext<Self>) {
        if index < self.model_rows.len() {
            let _row = self.model_rows.remove(index);
            self.refresh_effort(ctx);
            ctx.notify();
        }
    }

    fn is_valid(&self, app: &AppContext) -> bool {
        let name = self.endpoint_name_editor.as_ref(app).buffer_text(app);
        let url = self.endpoint_url_editor.as_ref(app).buffer_text(app);
        if self.limits_error(app).is_some() {
            return false;
        }
        let has_models = self.model_rows.iter().any(|row| {
            !row.name_editor
                .as_ref(app)
                .buffer_text(app)
                .trim()
                .is_empty()
        });
        match self.kind {
            EndpointKind::Api => is_endpoint_form_valid(&name, &url, has_models),
            // A CLI just needs a name + a command; the model is optional and it
            // has no key or URL to validate.
            EndpointKind::Cli => !name.trim().is_empty() && !url.trim().is_empty(),
        }
    }

    /// The fields in Tab order.
    fn editors<'a>(&'a self, app: &'a AppContext) -> Vec<&'a ViewHandle<EditorView>> {
        let mut editors: Vec<&ViewHandle<EditorView>> =
            vec![&self.endpoint_name_editor, &self.endpoint_url_editor];
        // A CLI agent has no key field.
        if self.kind == EndpointKind::Api {
            editors.push(&self.api_key_editor);
            editors.extend(self.headers.as_ref(app).editors());
        }
        for row in &self.model_rows {
            editors.push(&row.name_editor);
            editors.push(&row.alias_editor);
        }
        if self.effort_context.is_some() {
            editors.push(&self.effort_levels_editor);
        }
        if self.has_default_output() {
            editors.push(&self.default_output_editor);
        }
        if self.limit_fields.is_some() {
            editors.push(&self.context_window_editor);
            editors.push(&self.max_output_editor);
        }
        editors
    }

    /// Whether the connection has an output limit. A CLI agent keeps its own.
    fn has_default_output(&self) -> bool {
        self.effort_context.is_some() && self.kind == EndpointKind::Api
    }

    /// Focus the inspected model's **Context window**.
    fn focus_context_window(&self, ctx: &mut ViewContext<Self>) {
        if self.limit_fields.is_some() {
            self.focus_field(&self.context_window_editor, ctx);
        }
    }

    /// Focus `editor`, scrolling it into view.
    fn focus_field(&self, editor: &ViewHandle<EditorView>, ctx: &mut ViewContext<Self>) {
        ctx.focus(editor);
        self.scroll_to_field(editor);
        ctx.notify();
    }

    /// Scroll `editor` into view when the fields are next painted.
    fn scroll_to_field(&self, editor: &ViewHandle<EditorView>) {
        self.scroll_state.scroll_to_position(ScrollTarget {
            position_id: field_position_id(editor),
            mode: ScrollToPositionMode::FullyIntoView,
        });
    }

    fn focus_next_editor(&self, current: &ViewHandle<EditorView>, ctx: &mut ViewContext<Self>) {
        let editors = self.editors(ctx);
        if let Some(pos) = editors.iter().position(|e| *e == current) {
            let next = editors[(pos + 1) % editors.len()].clone();
            self.focus_field(&next, ctx);
        }
    }

    fn focus_prev_editor(&self, current: &ViewHandle<EditorView>, ctx: &mut ViewContext<Self>) {
        let editors = self.editors(ctx);
        if let Some(pos) = editors.iter().position(|e| *e == current) {
            let prev = if pos == 0 { editors.len() - 1 } else { pos - 1 };
            let prev = editors[prev].clone();
            self.focus_field(&prev, ctx);
        }
    }

    fn handle_endpoint_name_event(&mut self, event: &EditorEvent, ctx: &mut ViewContext<Self>) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) => {
                self.focus_field(&self.endpoint_url_editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_prev_editor(&self.endpoint_name_editor, ctx);
            }
            EditorEvent::Enter => {
                self.focus_field(&self.endpoint_url_editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                ctx.notify();
            }
            _ => {}
        }
    }

    fn handle_endpoint_url_event(&mut self, event: &EditorEvent, ctx: &mut ViewContext<Self>) {
        // For a CLI the key field is hidden, so Tab/Enter jumps straight to the
        // first model row; validation is API-only (a command is not a URL).
        let after_url = |me: &Self, ctx: &mut ViewContext<Self>| match me.kind {
            EndpointKind::Api => me.focus_field(&me.api_key_editor, ctx),
            EndpointKind::Cli => {
                if let Some(first_row) = me.model_rows.first() {
                    me.focus_field(&first_row.name_editor, ctx);
                }
            }
        };
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) => {
                if self.kind == EndpointKind::Api {
                    self.validate_url_field(ctx);
                }
                after_url(self, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                if self.kind == EndpointKind::Api {
                    self.validate_url_field(ctx);
                }
                self.focus_field(&self.endpoint_name_editor, ctx);
            }
            EditorEvent::Enter => {
                if self.kind == EndpointKind::Api {
                    self.validate_url_field(ctx);
                }
                after_url(self, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                // Whether replay holds effort back depends on the host (OpenRouter).
                self.refresh_effort(ctx);
                let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
                self.headers
                    .update(ctx, |headers, ctx| headers.set_base_url(&url, ctx));
                // A CLI command never enters an error state; only validate an API URL.
                if self.kind == EndpointKind::Api {
                    if !self.validate_url_field(ctx) {
                        ctx.notify();
                    }
                } else {
                    ctx.notify();
                }
            }
            _ => {}
        }
    }

    fn validate_url_field(&mut self, ctx: &mut ViewContext<Self>) -> bool {
        let url = self.endpoint_url_editor.as_ref(ctx).buffer_text(ctx);
        let had_error = self.url_has_error;
        self.url_has_error = !url.trim().is_empty() && validate_url(&url).is_err();
        let changed = self.url_has_error != had_error;
        if changed {
            ctx.notify();
        }
        changed
    }

    fn handle_api_key_event(&mut self, event: &EditorEvent, ctx: &mut ViewContext<Self>) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) | EditorEvent::Enter => {
                self.focus_next_editor(&self.api_key_editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_field(&self.endpoint_url_editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                ctx.notify();
            }
            _ => {}
        }
    }

    fn handle_model_editor_event(
        &mut self,
        editor: &ViewHandle<EditorView>,
        event: &EditorEvent,
        ctx: &mut ViewContext<Self>,
    ) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) | EditorEvent::Enter => {
                self.focus_next_editor(editor, ctx);
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                self.focus_prev_editor(editor, ctx);
            }
            EditorEvent::Escape => {
                self.cancel(ctx);
            }
            EditorEvent::Edited(_) => {
                // The effort levels follow the (first) model.
                self.refresh_effort(ctx);
                ctx.notify();
            }
            _ => {}
        }
    }
}

impl Entity for CustomEndpointModal {
    type Event = CustomEndpointModalEvent;
}

impl View for CustomEndpointModal {
    fn ui_name() -> &'static str {
        "CustomEndpointModal"
    }

    fn render(&self, app: &AppContext) -> Box<dyn Element> {
        let appearance = Appearance::as_ref(app);
        let theme = appearance.theme();

        let is_valid = self.is_valid(app);
        let is_editing = self.editing_index.is_some();

        let label_font_family = appearance.ui_font_family();
        let label_text_color = theme.active_ui_text_color().into();
        let label = move |text: &'static str| {
            Text::new(text, label_font_family, LABEL_FONT_SIZE)
                .with_color(label_text_color)
                .finish()
        };

        let button_style = UiComponentStyles {
            font_size: Some(14.),
            padding: Some(Coords::uniform(8.).left(12.).right(12.)),
            ..Default::default()
        };

        let mut column = Flex::column();

        // Description — a CLI agent is customized through its command line, not
        // a URL + key, so speak to that.
        let description = match self.kind {
            EndpointKind::Api => {
                "Provide the endpoint and model details. Paste your API key to finish connecting."
            }
            EndpointKind::Cli => {
                "Provide the command for your signed-in CLI agent. Add any flags it supports — model, thinking, etc. — and it'll be passed through."
            }
        };
        column.add_child(
            Container::new(
                Text::new(description, appearance.ui_font_family(), LABEL_FONT_SIZE)
                    .with_color(theme.nonactive_ui_text_color().into())
                    .soft_wrap(true)
                    .finish(),
            )
            .with_margin_bottom(16.)
            .finish(),
        );

        // Endpoint name
        column.add_child(
            Container::new(label("Connection name"))
                .with_margin_bottom(4.)
                .finish(),
        );
        column.add_child(
            Container::new(render_input(
                &self.endpoint_name_editor,
                INPUT_WIDTH,
                appearance,
            ))
            .with_margin_bottom(16.)
            .finish(),
        );

        // Endpoint URL — relabeled "Command" for a CLI agent.
        let url_label = match self.kind {
            EndpointKind::Api => "API endpoint",
            EndpointKind::Cli => "Command",
        };
        column.add_child(
            Container::new(label(url_label))
                .with_margin_bottom(4.)
                .finish(),
        );
        let url_border_fill = if self.url_has_error {
            theme.ui_error_color().into()
        } else {
            theme.outline()
        };
        column.add_child(
            Container::new(render_input(
                &self.endpoint_url_editor,
                INPUT_WIDTH,
                appearance,
            ))
            .with_border(Border::all(1.).with_border_fill(url_border_fill))
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
                uncaged_core::ui::radius::SMALL,
            )))
            .with_margin_bottom(16.)
            .finish(),
        );

        // API key — a CLI agent uses its own login, so it has no key field.
        if self.kind == EndpointKind::Api {
            column.add_child(
                Container::new(label("API key"))
                    .with_margin_bottom(4.)
                    .finish(),
            );
            column.add_child(
                Container::new(render_input(&self.api_key_editor, INPUT_WIDTH, appearance))
                    .with_margin_bottom(16.)
                    .finish(),
            );
        }

        // Request headers — takes no room when the connection can't have any.
        if self.kind == EndpointKind::Api {
            column.add_child(ChildView::new(&self.headers).finish());
        }

        // Model rows
        let has_remove_model_button = self.model_rows.len() > 1;
        let mut model_labels = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_spacing(MODEL_ROW_SPACING)
            .with_child(
                ConstrainedBox::new(label("Model"))
                    .with_width(MODEL_INPUT_WIDTH)
                    .finish(),
            )
            .with_child(
                ConstrainedBox::new(label("Label (optional)"))
                    .with_width(MODEL_INPUT_WIDTH)
                    .finish(),
            );
        if has_remove_model_button {
            model_labels.add_child(
                ConstrainedBox::new(Empty::new().finish())
                    .with_width(REMOVE_MODEL_BUTTON_COL_WIDTH)
                    .finish(),
            );
        }

        column.add_child(
            Container::new(model_labels.finish())
                .with_margin_bottom(4.)
                .finish(),
        );

        for (i, row) in self.model_rows.iter().enumerate() {
            let name_input = render_input(&row.name_editor, MODEL_INPUT_WIDTH, appearance);

            let alias_input = render_input(&row.alias_editor, MODEL_INPUT_WIDTH, appearance);

            let remove_button = if self.model_rows.len() > 1 {
                appearance
                    .ui_builder()
                    .close_button(20., row.remove_mouse_state.clone())
                    .build()
                    .on_click(move |ctx, _, _| {
                        ctx.dispatch_typed_action(CustomEndpointModalAction::RemoveModel(i));
                    })
                    .finish()
            } else {
                Empty::new().finish()
            };

            let mut row = Flex::row()
                .with_main_axis_size(MainAxisSize::Max)
                .with_cross_axis_alignment(CrossAxisAlignment::Center)
                .with_spacing(MODEL_ROW_SPACING)
                .with_child(name_input)
                .with_child(alias_input);
            if has_remove_model_button {
                row.add_child(
                    ConstrainedBox::new(remove_button)
                        .with_width(REMOVE_MODEL_BUTTON_COL_WIDTH)
                        .finish(),
                );
            }
            let row = row.finish();

            column.add_child(Container::new(row).with_margin_bottom(12.).finish());
        }

        // + Add model button
        column.add_child(
            Container::new(
                appearance
                    .ui_builder()
                    .button(
                        ButtonVariant::Secondary,
                        self.add_model_button_mouse_state.clone(),
                    )
                    .with_text_label("+ Add model".to_string())
                    .with_style(UiComponentStyles {
                        font_size: Some(14.),
                        padding: Some(Coords::uniform(6.).left(8.).right(8.)),
                        ..Default::default()
                    })
                    .build()
                    .on_click(move |ctx, _, _| {
                        ctx.dispatch_typed_action(CustomEndpointModalAction::AddModel);
                    })
                    .finish(),
            )
            .with_margin_bottom(24.)
            .finish(),
        );

        // Effort — Uncaged connections only.
        if self.effort_context.is_some() {
            column.add_child(
                Container::new(label("Effort"))
                    .with_margin_bottom(4.)
                    .finish(),
            );
            column.add_child(
                Container::new(
                    ConstrainedBox::new(ChildView::new(&self.effort_dropdown).finish())
                        .with_width(EFFORT_DROPDOWN_WIDTH)
                        .finish(),
                )
                .with_margin_bottom(4.)
                .finish(),
            );
            column.add_child(
                Container::new(
                    ConstrainedBox::new(
                        Text::new(
                            self.effort_note(),
                            appearance.ui_font_family(),
                            LABEL_FONT_SIZE,
                        )
                        .with_color(theme.nonactive_ui_text_color().into())
                        .soft_wrap(true)
                        .finish(),
                    )
                    .with_width(INPUT_WIDTH)
                    .finish(),
                )
                .with_margin_bottom(16.)
                .finish(),
            );
            // How effort is sent — HTTP connections only.
            if !self.effort_styles.is_empty() {
                column.add_child(
                    Container::new(label("Send effort as"))
                        .with_margin_bottom(4.)
                        .finish(),
                );
                column.add_child(
                    Container::new(
                        ConstrainedBox::new(ChildView::new(&self.effort_style_dropdown).finish())
                            .with_width(EFFORT_DROPDOWN_WIDTH)
                            .finish(),
                    )
                    .with_margin_bottom(4.)
                    .finish(),
                );
                column.add_child(
                    Container::new(
                        ConstrainedBox::new(
                            Text::new(
                                EFFORT_STYLE_NOTE,
                                appearance.ui_font_family(),
                                LABEL_FONT_SIZE,
                            )
                            .with_color(theme.nonactive_ui_text_color().into())
                            .soft_wrap(true)
                            .finish(),
                        )
                        .with_width(INPUT_WIDTH)
                        .finish(),
                    )
                    .with_margin_bottom(16.)
                    .finish(),
                );
            }
            column.add_child(
                Container::new(label("Effort levels (optional)"))
                    .with_margin_bottom(4.)
                    .finish(),
            );
            column.add_child(
                Container::new(render_input(
                    &self.effort_levels_editor,
                    INPUT_WIDTH,
                    appearance,
                ))
                .with_margin_bottom(24.)
                .finish(),
            );
            if self.has_default_output() {
                let note = self.default_output(app).note();
                let has_error = note.is_error;
                column.add_child(
                    Container::new(self.render_limit(
                        label("Default maximum output"),
                        LimitField::DefaultOutput,
                        note,
                        has_error,
                        appearance,
                    ))
                    .with_margin_bottom(24.)
                    .finish(),
                );
            }

            // Refresh models: ask the saved connection's provider again (#76).
            if self.refreshable_connection().is_some() {
                let mut refresh_button = appearance
                    .ui_builder()
                    .button(
                        ButtonVariant::Secondary,
                        self.refresh_models_mouse_state.clone(),
                    )
                    .with_text_label("Refresh models".to_string())
                    .with_style(UiComponentStyles {
                        font_size: Some(14.),
                        padding: Some(Coords::uniform(6.).left(8.).right(8.)),
                        ..Default::default()
                    });
                if self.refreshing_models {
                    refresh_button = refresh_button.disabled();
                }
                column.add_child(
                    Container::new(
                        refresh_button
                            .build()
                            .on_click(move |ctx, _, _| {
                                ctx.dispatch_typed_action(CustomEndpointModalAction::RefreshModels);
                            })
                            .finish(),
                    )
                    .with_margin_bottom(4.)
                    .finish(),
                );
                column.add_child(
                    Container::new(
                        ConstrainedBox::new(
                            Text::new(
                                self.discovery_note(),
                                appearance.ui_font_family(),
                                LABEL_FONT_SIZE,
                            )
                            .with_color(theme.nonactive_ui_text_color().into())
                            .soft_wrap(true)
                            .finish(),
                        )
                        .with_width(INPUT_WIDTH)
                        .finish(),
                    )
                    .with_margin_bottom(24.)
                    .finish(),
                );
            }
            // Per model: inspect one model's levels, controls and what's kept out
            // (GH100 invariants 14–16). It never changes the model requests use.
            if !self.inspected.model.is_empty() {
                self.render_model_inspector(&mut column, appearance, label);
            }
        }

        let dropdowns = [
            self.effort_dropdown.clone(),
            self.effort_style_dropdown.clone(),
            self.inspect_dropdown.clone(),
            self.effort_control_dropdown.clone(),
            self.reasoning_control_dropdown.clone(),
        ];
        let headers = self.headers.clone();
        let fields = ClippedScrollable::vertical(
            self.scroll_state.clone(),
            Container::new(column.finish())
                .with_padding_right(RIGHT_PADDING)
                .finish(),
            ScrollbarWidth::Auto,
            theme.nonactive_ui_text_color().into(),
            theme.active_ui_text_color().into(),
            ElementFill::None,
        )
        .with_overlayed_scrollbar()
        .with_padding_start(0.)
        .with_padding_end(4.)
        .with_wheel_blocked_while(move |app| {
            headers.as_ref(app).has_open_menu(app)
                || dropdowns
                    .iter()
                    .any(|dropdown| dropdown.as_ref(app).is_expanded())
        })
        .finish();

        // What stays in view under the fields: why the limits keep Save off, and the
        // buttons.
        let mut footer = Flex::column();
        if let Some(error) = self.limits_error(app) {
            footer.add_child(Self::render_error(error, appearance));
        }

        // Bottom buttons row
        let mut buttons_row = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Center);

        // Remove button (only when editing)
        if is_editing {
            buttons_row.add_child(ChildView::new(&self.remove_endpoint_button).finish());
        }

        buttons_row.add_child(Expanded::new(1., Empty::new().finish()).finish());

        buttons_row.add_child(
            appearance
                .ui_builder()
                .button(
                    ButtonVariant::Secondary,
                    self.cancel_button_mouse_state.clone(),
                )
                .with_text_label("Cancel".to_string())
                .with_style(button_style)
                .build()
                .on_click(move |ctx, _, _| {
                    ctx.dispatch_typed_action(CustomEndpointModalAction::Cancel);
                })
                .finish(),
        );

        let mut save_button = appearance
            .ui_builder()
            .button(ButtonVariant::Accent, self.save_button_mouse_state.clone())
            .with_text_label(if is_editing {
                "Save".to_string()
            } else {
                "Add connection".to_string()
            })
            .with_style(button_style);
        if !is_valid {
            save_button = save_button.disabled();
        }

        buttons_row.add_child(
            Container::new(
                save_button
                    .build()
                    .on_click(move |ctx, _, _| {
                        ctx.dispatch_typed_action(CustomEndpointModalAction::Save);
                    })
                    .finish(),
            )
            .with_margin_left(12.)
            .finish(),
        );

        footer.add_child(buttons_row.finish());

        Flex::column()
            .with_child(
                Shrinkable::new(1., SavePosition::new(fields, FIELDS_POSITION_ID).finish())
                    .finish(),
            )
            .with_child(
                Container::new(footer.finish())
                    .with_padding_top(16.)
                    .with_padding_right(RIGHT_PADDING)
                    .finish(),
            )
            .finish()
    }
}

/// Where the scrolling part, the fields, was painted.
const FIELDS_POSITION_ID: &str = "connection_editor_fields";

/// A text field that records its position so [`CustomEndpointModal::focus_field`] can scroll to it.
fn render_input(
    editor: &ViewHandle<EditorView>,
    width: f32,
    appearance: &Appearance,
) -> Box<dyn Element> {
    render_outlined_input(editor, width, false, appearance)
}

/// A text field, with its own outline in the error color for `has_error`.
pub(super) fn render_outlined_input(
    editor: &ViewHandle<EditorView>,
    width: f32,
    has_error: bool,
    appearance: &Appearance,
) -> Box<dyn Element> {
    let input = appearance
        .ui_builder()
        .text_input(editor.clone())
        .with_style(UiComponentStyles {
            width: Some(width),
            border_color: has_error.then(|| appearance.theme().ui_error_color().into()),
            ..Default::default()
        })
        .build()
        .finish();
    SavePosition::new(input, &field_position_id(editor)).finish()
}

/// Where `editor`'s field was painted, to scroll to it.
fn field_position_id(editor: &ViewHandle<EditorView>) -> String {
    format!("connection_editor_field_{}", editor.id())
}

/// The URL rules for an Uncaged connection. The local engine calls it from the
/// user's own machine, so local and LAN servers (Ollama, LM Studio, vLLM, …)
/// are the main use. `https://` works for any host. Plain `http://` is allowed
/// only for a host on this machine or the local network, so an API key and
/// prompts are never sent across the internet in cleartext.
fn validate_url(url: &str) -> Result<(), &'static str> {
    if url.trim().is_empty() {
        return Ok(());
    }
    let parsed = Url::parse(url.trim()).map_err(|_| "Invalid URL")?;
    let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
        return Err("URL must include a host");
    };
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_local_network_host(host) => Ok(()),
        "http" => Err("Use https:// for a server outside your local network"),
        _ => Err("URL must start with https:// or http://"),
    }
}

/// Whether the editor's fields are complete enough to save. The key is
/// optional: a blank key keeps the stored one, and local servers need none.
/// Whether a provider needs one is checked when the connection is used (it
/// shows "Needs key" until then).
fn is_endpoint_form_valid(name: &str, url: &str, has_models: bool) -> bool {
    !name.trim().is_empty() && !url.trim().is_empty() && has_models && validate_url(url).is_ok()
}

/// A host on this machine or the local network: `localhost`, a loopback,
/// private or link-local address, or a LAN name (`gpu-box`, `gpu-box.local`,
/// `nas.lan`, `box.home.arpa`, `svc.internal`).
fn is_local_network_host(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_restricted_ip(ip);
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost"
        || !host.contains('.')
        || [".localhost", ".local", ".lan", ".home.arpa", ".internal"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

fn is_restricted_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_restricted_ipv4(ip),
        IpAddr::V6(ip) => is_restricted_ipv6(ip),
    }
}

fn is_restricted_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_unspecified() || ip.is_private() || ip.is_link_local()
}

fn is_restricted_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || is_ipv6_unique_local(ip) || is_ipv6_link_local(ip)
    {
        return true;
    }
    if let Some(ipv4) = ip.to_ipv4_mapped() {
        return is_restricted_ipv4(ipv4);
    }
    false
}

fn is_ipv6_unique_local(ip: Ipv6Addr) -> bool {
    ip.segments()[0] & 0xfe00 == 0xfc00
}

fn is_ipv6_link_local(ip: Ipv6Addr) -> bool {
    ip.segments()[0] & 0xffc0 == 0xfe80
}
impl TypedActionView for CustomEndpointModal {
    type Action = CustomEndpointModalAction;

    fn handle_action(&mut self, action: &Self::Action, ctx: &mut ViewContext<Self>) {
        match action {
            CustomEndpointModalAction::Cancel => self.cancel(ctx),
            CustomEndpointModalAction::Save => self.save(ctx),
            CustomEndpointModalAction::AddModel => self.add_model(ctx),
            CustomEndpointModalAction::RemoveModel(index) => self.remove_model(*index, ctx),
            CustomEndpointModalAction::RemoveEndpoint => {
                if let Some(index) = self.editing_index {
                    ctx.emit(CustomEndpointModalEvent::RemoveEndpoint { index });
                }
            }
            CustomEndpointModalAction::SelectEffort(effort) => {
                self.select_effort(effort.clone(), ctx)
            }
            CustomEndpointModalAction::SelectEffortStyle(key) => {
                self.select_effort_style(key.clone(), ctx)
            }
            CustomEndpointModalAction::RefreshModels => self.refresh_models(ctx),
            CustomEndpointModalAction::InspectModel(model) => {
                self.inspected_model = Some(model.clone());
                // The model picker is handling this click: rebuild only the controls.
                self.resolve_inspector(false, true, ctx);
            }
            CustomEndpointModalAction::SetModelControl { subject, dont_send } => {
                self.set_model_control(*subject, *dont_send, true, ctx);
            }
            CustomEndpointModalAction::TryAgain(key) => self.try_again(key, ctx),
            CustomEndpointModalAction::ApplySuggestion(subject) => {
                self.set_model_control(*subject, true, false, ctx);
            }
            CustomEndpointModalAction::ResetLimit(field) => self.reset_limit(*field, ctx),
        }
    }
}

#[cfg(test)]
#[path = "custom_inference_modal_tests.rs"]
mod tests;

pub struct CustomEndpointModalViewState {
    state: ModalViewState<Modal<CustomEndpointModal>>,
}

impl CustomEndpointModalViewState {
    pub fn new(state: ModalViewState<Modal<CustomEndpointModal>>) -> Self {
        Self { state }
    }

    pub fn is_open(&self) -> bool {
        self.state.is_open()
    }

    pub fn render(&self) -> Box<dyn Element> {
        self.state.render()
    }

    pub fn set_title<T: View>(&mut self, title: Option<String>, ctx: &mut ViewContext<T>) {
        self.state.view.update(ctx, |modal, ctx| {
            modal.set_title(title);
            ctx.notify();
        });
    }

    /// Switch the form between API-endpoint and CLI-agent modes (see
    /// [`EndpointKind`]). Call before `prefill`/`open`.
    pub fn set_kind<T: View>(&mut self, kind: EndpointKind, ctx: &mut ViewContext<T>) {
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.set_kind(kind, ctx);
            });
        });
    }

    /// Show the effort section for an Uncaged connection (see
    /// [`CustomEndpointModal::set_effort`]). Call after `prefill`.
    pub fn set_effort<T: View>(
        &mut self,
        context: EffortContext,
        choice: Option<String>,
        manual_levels: &[String],
        style: Option<String>,
        ctx: &mut ViewContext<T>,
    ) {
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.set_effort(context, choice, manual_levels, style, ctx);
            });
        });
    }

    /// Show the request headers (see [`CustomEndpointModal::set_headers`]). Call after
    /// `prefill`.
    pub fn set_headers<T: View>(&mut self, saved: Option<SavedHeaders>, ctx: &mut ViewContext<T>) {
        self.state.view.update(ctx, |modal, ctx| {
            modal
                .body()
                .update(ctx, |body, ctx| body.set_headers(saved, ctx));
        });
    }

    /// See [`CustomEndpointModal::show_header_failure`].
    pub fn show_header_failure<T: View>(
        &mut self,
        failure: &HeaderFailure,
        ctx: &mut ViewContext<T>,
    ) -> bool {
        self.state.view.update(ctx, |modal, ctx| {
            modal
                .body()
                .update(ctx, |body, ctx| body.show_header_failure(failure, ctx))
        })
    }

    pub fn prefill<T: View>(
        &mut self,
        endpoint: Option<&CustomEndpoint>,
        editing_index: Option<usize>,
        ctx: &mut ViewContext<T>,
    ) {
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.prefill(endpoint, editing_index, ctx);
            });
        });
    }

    pub fn open<T: View>(&mut self, ctx: &mut ViewContext<T>) {
        self.state.open();
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.on_open(ctx);
            });
        });
    }

    /// Focus the **Context window** of the model in use. Call after `open`.
    pub fn focus_context_window<T: View>(&mut self, ctx: &mut ViewContext<T>) {
        self.state.view.update(ctx, |modal, ctx| {
            modal
                .body()
                .update(ctx, |body, ctx| body.focus_context_window(ctx));
        });
    }

    pub fn close<T: View>(&mut self, ctx: &mut ViewContext<T>) {
        self.state.close();
        self.state.view.update(ctx, |modal, ctx| {
            modal.body().update(ctx, |body, ctx| {
                body.on_close(ctx);
            });
        });
    }
}
