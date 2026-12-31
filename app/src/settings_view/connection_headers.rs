//! The extra headers of an OpenAI-compatible connection (#173): a self-contained list of
//! rows that the connection editor shows. It never holds a saved secret, only that there
//! is one, and leaves checking what's typed to the engine.

use uncaged_editor::editor::NavigationKey;
use uncaged_ui::elements::{
    ChildView, ConstrainedBox, Container, CrossAxisAlignment, Flex, MouseStateHandle,
    ParentElement, SavePosition, Text,
};
use uncaged_ui::ui_components::button::ButtonVariant;
use uncaged_ui::ui_components::components::{Coords, UiComponent, UiComponentStyles};
use uncaged_ui::{
    AppContext, Element, Entity, SingletonEntity, TypedActionView, View, ViewContext, ViewHandle,
};

use super::custom_inference_modal::{
    render_outlined_input, INPUT_WIDTH, LABEL_FONT_SIZE, MODEL_INPUT_WIDTH, MODEL_ROW_SPACING,
    REMOVE_MODEL_BUTTON_COL_WIDTH,
};
use crate::appearance::{Appearance, AppearanceEvent};
use crate::editor::{
    EditorView, Event as EditorEvent, PropagateAndNoOpNavigationKeys, SingleLineEditorOptions,
    TextOptions,
};
use crate::uncaged::{
    HeaderEdit, HeaderEdits, HeaderFailure, HeaderKind, HeaderRowView, HeaderValueEdit,
    SavedHeaders,
};
use crate::view_components::{Dropdown, DropdownItem};

const SESSION_LABEL: &str = "Conversation session UUID";
const SECRET_LABEL: &str = "Secret value";
const UNSUPPORTED_LABEL: &str = "Unsupported value";

const INTRO: &str = "Sent with every model request on this connection. A secret is only sent to \
     the API endpoint it was entered for.";
const UNREADABLE: &str = "The saved headers can't be read, so requests on this connection fail. \
     Correct them in connections.json.";
const UNSUPPORTED: &str = "Uncaged can't use the saved value, so requests on this connection \
     fail. Replace or remove it.";
const OTHER_URL: &str = "This secret was saved for another API endpoint and isn't sent to this \
     one. Enter it again.";

/// What a row sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderSource {
    SessionUuid,
    Secret,
    /// The saved value, which this version can't use.
    Unsupported,
}

impl HeaderSource {
    fn label(self) -> &'static str {
        match self {
            HeaderSource::SessionUuid => SESSION_LABEL,
            HeaderSource::Secret => SECRET_LABEL,
            HeaderSource::Unsupported => UNSUPPORTED_LABEL,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionHeadersAction {
    Add,
    /// Remove the row with this ID.
    Remove(usize),
    /// Choose what the row with this ID sends.
    SelectSource(usize, HeaderSource),
}

pub enum ConnectionHeadersEvent {
    /// Tab or Enter in a field, to go to the next one of the whole form.
    FocusNext(ViewHandle<EditorView>),
    FocusPrevious(ViewHandle<EditorView>),
    /// Focus this field, and bring its whole row into view, with what's under it.
    FocusInRow {
        editor: ViewHandle<EditorView>,
        row_position_id: String,
    },
    Escape,
}

struct HeaderRow {
    /// Stays the same when other rows are removed.
    id: usize,
    name_editor: ViewHandle<EditorView>,
    source_dropdown: ViewHandle<Dropdown<ConnectionHeadersAction>>,
    source: HeaderSource,
    value_editor: ViewHandle<EditorView>,
    remove_mouse_state: MouseStateHandle,
    /// The saved header the row started as, and its index in [`ConnectionHeaders::saved`].
    saved: Option<(usize, HeaderRowView)>,
}

impl HeaderRow {
    fn name(&self, app: &AppContext) -> String {
        self.name_editor.as_ref(app).buffer_text(app)
    }

    fn value(&self, app: &AppContext) -> String {
        self.value_editor.as_ref(app).buffer_text(app)
    }

    fn saved_kind(&self) -> Option<&HeaderKind> {
        self.saved.as_ref().map(|(_, saved)| &saved.kind)
    }

    /// Whether it has a saved secret that can be kept at `base_url`; `None` without one.
    fn saved_secret_fits(&self, base_url: &str) -> Option<bool> {
        match self.saved_kind()? {
            HeaderKind::Secret { destination } => {
                Some(crate::uncaged::secret_is_for(destination, base_url))
            }
            HeaderKind::SessionUuid | HeaderKind::Unsupported => None,
        }
    }

    fn value_placeholder(&self, base_url: &str) -> &'static str {
        match self.saved_secret_fits(base_url) {
            Some(true) => "Saved. Leave blank to keep it.",
            Some(false) => "Enter the value again",
            None => "Value",
        }
    }

    /// Where the row was painted, to scroll to it.
    fn position_id(&self) -> String {
        format!("connection_header_row_{}", self.name_editor.id())
    }

    /// An added row that was never filled in. Saving leaves it out.
    fn is_untouched(&self, app: &AppContext) -> bool {
        self.saved.is_none()
            && self.source == HeaderSource::Secret
            && self.name(app).trim().is_empty()
            && self.value(app).trim().is_empty()
    }

    fn edit(&self, app: &AppContext) -> HeaderEdit {
        let name = self.name(app);
        let typed = self.value(app);
        let keep = self.saved.as_ref().filter(|(_, saved)| match self.source {
            // A session header can be renamed: nothing secret goes out under the new name.
            HeaderSource::SessionUuid => {
                saved.kind == HeaderKind::SessionUuid && saved.name == name
            }
            HeaderSource::Secret => {
                matches!(saved.kind, HeaderKind::Secret { .. }) && typed.trim().is_empty()
            }
            HeaderSource::Unsupported => true,
        });
        let value = match (keep, self.source) {
            (Some((index, _)), _) => HeaderValueEdit::Keep(*index),
            (None, HeaderSource::SessionUuid) => HeaderValueEdit::SessionUuid,
            (None, HeaderSource::Secret | HeaderSource::Unsupported) => {
                HeaderValueEdit::Secret(typed)
            }
        };
        HeaderEdit { name, value }
    }
}

/// Why the row with this ID couldn't be saved.
struct RowError {
    row: usize,
    in_value: bool,
    reason: String,
}

pub struct ConnectionHeaders {
    /// What the connection had when the editor opened. `None` hides the section.
    saved: Option<SavedHeaders>,
    rows: Vec<HeaderRow>,
    next_id: usize,
    base_url: String,
    /// The headers Uncaged sets itself at that URL.
    managed: Vec<String>,
    error: Option<RowError>,
    add_mouse_state: MouseStateHandle,
}

impl ConnectionHeaders {
    pub fn new(ctx: &mut ViewContext<Self>) -> Self {
        ctx.subscribe_to_model(&Appearance::handle(ctx), |me, _, event, ctx| {
            if let AppearanceEvent::ThemeChanged = event {
                me.update_text_colors(ctx);
            }
        });
        Self {
            saved: None,
            rows: Vec::new(),
            next_id: 0,
            base_url: String::new(),
            managed: Vec::new(),
            error: None,
            add_mouse_state: Default::default(),
        }
    }

    /// Start over with a connection's saved headers. `None` is a connection that can't
    /// have any.
    pub fn load(
        &mut self,
        saved: Option<SavedHeaders>,
        base_url: &str,
        ctx: &mut ViewContext<Self>,
    ) {
        self.error = None;
        self.base_url = base_url.to_owned();
        self.managed = crate::uncaged::managed_headers(base_url);
        self.rows.clear();
        let rows = saved.as_ref().map(|saved| saved.rows.clone());
        self.saved = saved;
        for (index, row) in rows.into_iter().flatten().enumerate() {
            self.push_row(Some((index, row)), ctx);
        }
        ctx.notify();
    }

    /// Follow the form's URL field.
    pub fn set_base_url(&mut self, base_url: &str, ctx: &mut ViewContext<Self>) {
        if self.base_url == base_url {
            return;
        }
        self.base_url = base_url.to_owned();
        self.managed = crate::uncaged::managed_headers(base_url);
        for row in &self.rows {
            let placeholder = row.value_placeholder(base_url);
            row.value_editor.update(ctx, |editor, ctx| {
                editor.set_placeholder_text(placeholder, ctx);
            });
        }
        // It may have been about the URL.
        self.error = None;
        ctx.notify();
    }

    /// The changes to save, or `None` to leave the headers as they are.
    pub fn edits(&self, app: &AppContext) -> Option<HeaderEdits> {
        let saved = self.saved.as_ref().filter(|saved| !saved.unreadable)?;
        Some(HeaderEdits {
            before: saved.rows.clone(),
            rows: self.submitted(app).map(|row| row.edit(app)).collect(),
        })
    }

    /// The rows that [`Self::edits`] lists, in its order.
    fn submitted<'a>(&'a self, app: &'a AppContext) -> impl Iterator<Item = &'a HeaderRow> {
        self.rows.iter().filter(move |row| !row.is_untouched(app))
    }

    /// Show why the last [`Self::edits`] couldn't be saved, at the field it's about.
    /// Returns false if that isn't one of the rows.
    pub fn show_failure(&mut self, failure: &HeaderFailure, ctx: &mut ViewContext<Self>) -> bool {
        let Some(row) = failure.row.and_then(|index| self.submitted(ctx).nth(index)) else {
            return false;
        };
        // Only a secret has a value field.
        let in_value = failure.in_value && row.source == HeaderSource::Secret;
        let editor = if in_value {
            row.value_editor.clone()
        } else {
            row.name_editor.clone()
        };
        let row_position_id = row.position_id();
        self.error = Some(RowError {
            row: row.id,
            in_value,
            reason: failure.reason.clone(),
        });
        ctx.emit(ConnectionHeadersEvent::FocusInRow {
            editor,
            row_position_id,
        });
        ctx.notify();
        true
    }

    /// The fields in Tab order.
    pub fn editors(&self) -> Vec<&ViewHandle<EditorView>> {
        let mut editors = Vec::new();
        for row in &self.rows {
            editors.push(&row.name_editor);
            if row.source == HeaderSource::Secret {
                editors.push(&row.value_editor);
            }
        }
        editors
    }

    /// Whether one of the rows' menus is open.
    pub fn has_open_menu(&self, app: &AppContext) -> bool {
        self.rows
            .iter()
            .any(|row| row.source_dropdown.as_ref(app).is_expanded())
    }

    fn new_editor(
        &self,
        is_password: bool,
        placeholder: &'static str,
        text: &str,
        ctx: &mut ViewContext<Self>,
    ) -> ViewHandle<EditorView> {
        let appearance = Appearance::as_ref(ctx);
        let font_family = appearance.ui_font_family();
        let text_colors = crate::settings_view::editor_text_colors(appearance);
        let editor = ctx.add_typed_action_view(move |ctx| {
            let options = SingleLineEditorOptions {
                is_password,
                text: TextOptions {
                    font_family_override: Some(font_family),
                    text_colors_override: Some(text_colors),
                    ..Default::default()
                },
                propagate_and_no_op_vertical_navigation_keys:
                    PropagateAndNoOpNavigationKeys::Always,
                // A changed secret can't be seen, so it's refused on Save instead.
                convert_newline_to_space: !is_password,
                ..Default::default()
            };
            let mut editor = EditorView::single_line(options, ctx);
            editor.set_placeholder_text(placeholder, ctx);
            editor
        });
        // Nothing to undo in a field that was just filled in.
        editor.update(ctx, |editor, ctx| {
            editor.system_reset_buffer_text(text, ctx);
        });
        ctx.subscribe_to_view(&editor, |me, editor, event, ctx| {
            me.handle_editor_event(&editor, event, ctx);
        });
        editor
    }

    fn push_row(&mut self, saved: Option<(usize, HeaderRowView)>, ctx: &mut ViewContext<Self>) {
        let id = self.next_id;
        self.next_id += 1;
        let kind = saved.as_ref().map(|(_, saved)| &saved.kind);
        let source = match kind {
            Some(HeaderKind::SessionUuid) => HeaderSource::SessionUuid,
            Some(HeaderKind::Secret { .. }) | None => HeaderSource::Secret,
            Some(HeaderKind::Unsupported) => HeaderSource::Unsupported,
        };
        let name = saved.as_ref().map_or("", |(_, saved)| saved.name.as_str());
        let name_editor = self.new_editor(false, "e.g. X-Team-Token", name, ctx);
        let value_editor = self.new_editor(true, "", "", ctx);

        let mut sources = vec![HeaderSource::Secret, HeaderSource::SessionUuid];
        if source == HeaderSource::Unsupported {
            sources.insert(0, source);
        }
        let selected = sources.iter().position(|other| *other == source);
        let items = sources
            .into_iter()
            .map(|source| {
                DropdownItem::new(
                    source.label(),
                    ConnectionHeadersAction::SelectSource(id, source),
                )
            })
            .collect();
        let source_dropdown = ctx.add_typed_action_view(move |ctx| {
            let mut dropdown = Dropdown::new(ctx);
            dropdown.set_top_bar_max_width(MODEL_INPUT_WIDTH);
            dropdown.set_menu_width(MODEL_INPUT_WIDTH, ctx);
            dropdown.set_items(items, ctx);
            dropdown.set_selected_by_index(selected.unwrap_or(0), ctx);
            dropdown
        });
        let row = HeaderRow {
            id,
            name_editor,
            source_dropdown,
            source,
            value_editor,
            remove_mouse_state: Default::default(),
            saved,
        };
        let placeholder = row.value_placeholder(&self.base_url);
        row.value_editor.update(ctx, |editor, ctx| {
            editor.set_placeholder_text(placeholder, ctx);
        });
        self.rows.push(row);
    }

    fn add(&mut self, ctx: &mut ViewContext<Self>) {
        self.push_row(None, ctx);
        if let Some(row) = self.rows.last() {
            ctx.emit(ConnectionHeadersEvent::FocusInRow {
                editor: row.name_editor.clone(),
                row_position_id: row.position_id(),
            });
        }
        ctx.notify();
    }

    fn remove(&mut self, id: usize, ctx: &mut ViewContext<Self>) {
        self.rows.retain(|row| row.id != id);
        // It can also be about a duplicate of the removed row.
        self.error = None;
        ctx.notify();
    }

    /// A pick in a row's dropdown, which is still handling the click and already shows
    /// the pick: updating it from here panics with "Circular view update" (#98).
    fn select_source(&mut self, id: usize, source: HeaderSource, ctx: &mut ViewContext<Self>) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.source = source;
            self.error = None;
            ctx.notify();
        }
    }

    fn handle_editor_event(
        &mut self,
        editor: &ViewHandle<EditorView>,
        event: &EditorEvent,
        ctx: &mut ViewContext<Self>,
    ) {
        match event {
            EditorEvent::Navigate(NavigationKey::Tab) | EditorEvent::Enter => {
                ctx.emit(ConnectionHeadersEvent::FocusNext(editor.clone()));
            }
            EditorEvent::Navigate(NavigationKey::ShiftTab) => {
                ctx.emit(ConnectionHeadersEvent::FocusPrevious(editor.clone()));
            }
            EditorEvent::Escape => ctx.emit(ConnectionHeadersEvent::Escape),
            EditorEvent::Edited(_) => {
                // A line break copied along with a value isn't part of it, and would leave
                // the field showing an empty line.
                let text = editor.as_ref(ctx).buffer_text(ctx);
                let line = text.trim_end_matches(['\r', '\n']);
                if line != text {
                    editor.update(ctx, |editor, ctx| editor.set_buffer_text(line, ctx));
                }
                self.error = None;
                ctx.notify();
            }
            _ => {}
        }
    }

    fn update_text_colors(&mut self, ctx: &mut ViewContext<Self>) {
        let text_colors = crate::settings_view::editor_text_colors(Appearance::as_ref(ctx));
        for row in &self.rows {
            for editor in [&row.name_editor, &row.value_editor] {
                let colors = text_colors.clone();
                editor.update(ctx, move |editor, ctx| {
                    editor.set_text_colors(colors, ctx);
                });
            }
        }
    }

    /// What's shown under a row, and whether it's an error.
    fn note(&self, row: &HeaderRow, app: &AppContext) -> Option<(String, bool)> {
        if let Some(error) = self.error.as_ref().filter(|error| error.row == row.id) {
            return Some((error.reason.clone(), true));
        }
        match row.source {
            HeaderSource::Unsupported => Some((UNSUPPORTED.to_owned(), true)),
            HeaderSource::Secret
                if row.saved_secret_fits(&self.base_url) == Some(false)
                    && row.value(app).trim().is_empty() =>
            {
                Some((OTHER_URL.to_owned(), true))
            }
            HeaderSource::Secret | HeaderSource::SessionUuid => None,
        }
    }

    fn render_text(text: String, is_error: bool, appearance: &Appearance) -> Box<dyn Element> {
        let theme = appearance.theme();
        let color = if is_error {
            theme.ui_error_color()
        } else {
            theme.nonactive_ui_text_color().into()
        };
        ConstrainedBox::new(
            Text::new(text, appearance.ui_font_family(), LABEL_FONT_SIZE)
                .with_color(color)
                .soft_wrap(true)
                .finish(),
        )
        .with_width(INPUT_WIDTH)
        .finish()
    }

    fn render_row(
        &self,
        row: &HeaderRow,
        appearance: &Appearance,
        app: &AppContext,
    ) -> Box<dyn Element> {
        let error_in = |in_value| {
            self.error
                .as_ref()
                .is_some_and(|error| error.row == row.id && error.in_value == in_value)
        };
        let id = row.id;
        let remove = appearance
            .ui_builder()
            .close_button(20., row.remove_mouse_state.clone())
            .build()
            .on_click(move |ctx, _, _| {
                ctx.dispatch_typed_action(ConnectionHeadersAction::Remove(id));
            })
            .finish();
        let mut column = Flex::column().with_spacing(4.).with_child(
            Flex::row()
                .with_cross_axis_alignment(CrossAxisAlignment::Center)
                .with_spacing(MODEL_ROW_SPACING)
                .with_child(render_outlined_input(
                    &row.name_editor,
                    MODEL_INPUT_WIDTH,
                    error_in(false),
                    appearance,
                ))
                .with_child(
                    ConstrainedBox::new(ChildView::new(&row.source_dropdown).finish())
                        .with_width(MODEL_INPUT_WIDTH)
                        .finish(),
                )
                .with_child(
                    ConstrainedBox::new(remove)
                        .with_width(REMOVE_MODEL_BUTTON_COL_WIDTH)
                        .finish(),
                )
                .finish(),
        );
        if row.source == HeaderSource::Secret {
            column.add_child(render_outlined_input(
                &row.value_editor,
                INPUT_WIDTH,
                error_in(true),
                appearance,
            ));
        }
        if let Some((text, is_error)) = self.note(row, app) {
            column.add_child(Self::render_text(text, is_error, appearance));
        }
        Container::new(SavePosition::new(column.finish(), &row.position_id()).finish())
            .with_margin_bottom(12.)
            .finish()
    }
}

impl Entity for ConnectionHeaders {
    type Event = ConnectionHeadersEvent;
}

impl View for ConnectionHeaders {
    fn ui_name() -> &'static str {
        "ConnectionHeaders"
    }

    fn render(&self, app: &AppContext) -> Box<dyn Element> {
        let mut column = Flex::column();
        let Some(saved) = &self.saved else {
            return column.finish();
        };
        let appearance = Appearance::as_ref(app);
        let theme = appearance.theme();
        column.add_child(
            Container::new(
                Text::new(
                    "Request headers (optional)",
                    appearance.ui_font_family(),
                    LABEL_FONT_SIZE,
                )
                .with_color(theme.active_ui_text_color().into())
                .finish(),
            )
            .with_margin_bottom(4.)
            .finish(),
        );
        let (intro, is_error) = if saved.unreadable {
            (UNREADABLE, true)
        } else {
            (INTRO, false)
        };
        column.add_child(
            Container::new(Self::render_text(intro.to_owned(), is_error, appearance))
                .with_margin_bottom(8.)
                .finish(),
        );
        for name in &self.managed {
            let text = format!("{name}: {SESSION_LABEL}. Uncaged adds this header itself.");
            column.add_child(
                Container::new(Self::render_text(text, false, appearance))
                    .with_margin_bottom(8.)
                    .finish(),
            );
        }
        for row in &self.rows {
            column.add_child(self.render_row(row, appearance, app));
        }
        if !saved.unreadable {
            column.add_child(
                appearance
                    .ui_builder()
                    .button(ButtonVariant::Secondary, self.add_mouse_state.clone())
                    .with_text_label("+ Add header".to_string())
                    .with_style(UiComponentStyles {
                        font_size: Some(14.),
                        padding: Some(Coords::uniform(6.).left(8.).right(8.)),
                        ..Default::default()
                    })
                    .build()
                    .on_click(move |ctx, _, _| {
                        ctx.dispatch_typed_action(ConnectionHeadersAction::Add);
                    })
                    .finish(),
            );
        }
        Container::new(column.finish())
            .with_margin_bottom(24.)
            .finish()
    }
}

impl TypedActionView for ConnectionHeaders {
    type Action = ConnectionHeadersAction;

    fn handle_action(&mut self, action: &Self::Action, ctx: &mut ViewContext<Self>) {
        match action {
            ConnectionHeadersAction::Add => self.add(ctx),
            ConnectionHeadersAction::Remove(id) => self.remove(*id, ctx),
            ConnectionHeadersAction::SelectSource(id, source) => {
                self.select_source(*id, *source, ctx)
            }
        }
    }
}

#[cfg(test)]
#[path = "connection_headers_tests.rs"]
mod tests;
