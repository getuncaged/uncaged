//! How much of the model's context window a conversation takes (#139): the footer's ring
//! and the details it opens.

use uncaged_core::ui::radius;
use uncaged_core::ui::theme::color::internal_colors;
use uncaged_core::ui::theme::Fill;
use uncaged_ui::elements::{
    Border, ChildView, ConstrainedBox, Container, CornerRadius, CrossAxisAlignment, Element, Empty,
    Expanded, Flex, MainAxisSize, ParentElement, Radius, Rect, Text,
};
use uncaged_ui::fonts::{Properties, Weight};
use uncaged_ui::{AppContext, SingletonEntity, ViewHandle};

use crate::ai::agent::conversation::AIConversation;
use crate::appearance::Appearance;
use crate::settings_view::format_tokens;
use crate::uncaged::ActiveContext;
use crate::view_components::action_button::ActionButton;

/// The share of the usable space from which it's running low.
pub const LOW_SPACE_USAGE: f32 = 0.75;

const DETAILS_WIDTH: f32 = 300.;
const DETAILS_PADDING: f32 = 14.;
const BAR_HEIGHT: f32 = 10.;
const BAR_GAP: f32 = 2.;
/// The least width of any part of the bar, so a small one still shows, as a dot.
const BAR_MIN_PART: f32 = BAR_HEIGHT;

/// How far a message would take a conversation (or itself alone) over the usable space.
/// `None` if it fits.
pub fn tokens_over(conversation: Option<u32>, message: u32, usable_input: u32) -> Option<u32> {
    let over = conversation
        .unwrap_or_default()
        .saturating_add(message)
        .saturating_sub(usable_input);
    (over > 0).then_some(over)
}

/// A conversation's size, against the space the model in use has for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextUsage {
    /// An estimate of the conversation as the next request will send it.
    conversation: u32,
    /// The last request, as its provider counted it.
    last_request: Option<u32>,
    /// The most a conversation can take; `None` while the window isn't known.
    usable_input: Option<u32>,
    reserved_output: u32,
}

impl ContextUsage {
    /// `None` before the conversation's first reply, and for an agent that keeps its own
    /// context.
    pub fn of(conversation: &AIConversation, context: &ActiveContext) -> Option<Self> {
        Some(Self {
            conversation: conversation.estimated_tokens()?,
            last_request: conversation.reported_input_tokens(),
            usable_input: context.usable_input,
            reserved_output: context.reserved_output,
        })
    }

    /// The share of the usable space that's taken, from 0 to 1. `None` while the window
    /// isn't known.
    pub fn used(&self) -> Option<f32> {
        match self.usable_input? {
            // The reply takes the whole window.
            0 => Some(1.),
            usable => Some((self.conversation as f32 / usable as f32).min(1.)),
        }
    }

    pub fn is_low(&self) -> bool {
        self.used().is_some_and(|used| used >= LOW_SPACE_USAGE)
    }

    /// "~19% left".
    pub fn space_left(&self) -> Option<String> {
        let left = ((1. - self.used()?) * 100.).round();
        Some(format!("~{left}% left"))
    }

    /// What stands beside the ring: the space left, once it's running low.
    pub fn ring_label(&self) -> String {
        self.space_left()
            .filter(|_| self.is_low())
            .unwrap_or_default()
    }

    /// The details' lines: what each number is, and the number.
    fn rows(&self) -> Vec<(&'static str, String)> {
        let mut rows = vec![(
            "Conversation (estimated)",
            format!("~{}", format_tokens(self.conversation)),
        )];
        if let Some(usable) = self.usable_input {
            rows.push(("Usable input", format_tokens(usable)));
            rows.push(("Reserved for output", format_tokens(self.reserved_output)));
        }
        if let Some(tokens) = self.last_request {
            rows.push(("Last request (from provider)", format_tokens(tokens)));
        }
        rows
    }

    /// What to do when the numbers don't say how much space is left, or why there is none.
    fn advice(&self) -> Option<&'static str> {
        match self.usable_input {
            None => Some("Set this model's context window to see how much space is left."),
            Some(0) => Some(
                "The space reserved for output, with a safety margin, takes the whole context \
                 window. Set a larger window if the model has one. Lowering the maximum output \
                 or the effort may also help.",
            ),
            Some(_) => None,
        }
    }

    /// The widths of the bar's parts in `width`: the conversation, what's left for it
    /// (`None` when it's full) and the reply.
    fn bar_parts(&self, width: f32) -> Option<(f32, Option<f32>, f32)> {
        let used = self.used()?;
        let usable = self.usable_input? as f32;
        let reserved = self.reserved_output as f32;
        let parts = width - 2. * BAR_GAP;
        let reply = (parts * reserved / (usable + reserved).max(1.))
            .clamp(BAR_MIN_PART, parts - 2. * BAR_MIN_PART);
        let input = parts - reply;
        if used >= 1. {
            return Some((input + BAR_GAP, None, reply));
        }
        let conversation = (input * used).clamp(BAR_MIN_PART, input - BAR_MIN_PART);
        Some((conversation, Some(input - conversation), reply))
    }

    /// What the ring opens. `set_window_button` is offered with [`Self::advice`].
    pub fn render_details(
        &self,
        set_window_button: &ViewHandle<ActionButton>,
        app: &AppContext,
    ) -> Box<dyn Element> {
        let appearance = Appearance::as_ref(app);
        let theme = appearance.theme();
        let background = theme.surface_1();
        let main_color = theme.main_text_color(background).into_solid();
        let sub_color = theme.sub_text_color(background).into_solid();
        let text = |text: String, color| {
            Text::new(text, appearance.ui_font_family(), appearance.ui_font_size())
                .with_color(color)
        };
        let title = |title: String| {
            text(title, main_color)
                .with_style(Properties::default().weight(Weight::Semibold))
                .finish()
        };
        let line = |name: Box<dyn Element>, value: Box<dyn Element>| {
            Flex::row()
                .with_main_axis_size(MainAxisSize::Max)
                .with_cross_axis_alignment(CrossAxisAlignment::Center)
                .with_child(name)
                .with_child(Expanded::new(1., Empty::new().finish()).finish())
                .with_child(value)
                .finish()
        };

        let mut column = Flex::column()
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_spacing(8.);
        match self.space_left() {
            Some(left) => {
                column.add_child(line(title("Context".to_string()), title(left)));
            }
            None => column.add_child(title("Context window unknown".to_string())),
        }
        let width = DETAILS_WIDTH - 2. * (DETAILS_PADDING + 1.);
        if let Some((conversation, left, reply)) = self.bar_parts(width) {
            let part = |width: f32, fill: Fill| {
                ConstrainedBox::new(
                    Rect::new()
                        .with_background(fill)
                        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(radius::SMALL)))
                        .finish(),
                )
                .with_width(width)
                .with_height(BAR_HEIGHT)
                .finish()
            };
            let used_fill = if self.is_low() {
                Fill::Solid(theme.ansi_fg_red())
            } else {
                theme.accent()
            };
            let mut bar = Flex::row()
                .with_spacing(BAR_GAP)
                .with_child(part(conversation, used_fill));
            if let Some(left) = left {
                bar.add_child(part(left, internal_colors::fg_overlay_4(theme)));
            }
            bar.add_child(part(reply, internal_colors::fg_overlay_5(theme)));
            column.add_child(bar.finish());
        }
        for (name, value) in self.rows() {
            column.add_child(line(
                text(name.to_string(), sub_color).finish(),
                text(value, main_color).finish(),
            ));
        }
        if let Some(advice) = self.advice() {
            column.add_child(text(advice.to_string(), sub_color).soft_wrap(true).finish());
            column.add_child(
                Flex::row()
                    .with_child(ChildView::new(set_window_button).finish())
                    .finish(),
            );
        }
        ConstrainedBox::new(
            Container::new(column.finish())
                .with_uniform_padding(DETAILS_PADDING)
                .with_background(background)
                .with_corner_radius(CornerRadius::with_all(Radius::Pixels(radius::MEDIUM)))
                .with_border(Border::all(1.).with_border_fill(theme.outline()))
                .finish(),
        )
        .with_width(DETAILS_WIDTH)
        .finish()
    }
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
