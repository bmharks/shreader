//! Keeps a scrolling list where it is on screen when its items change.
//!
//! `keep_place` wraps a `scrollable` whose items are containers with ids.
//! Every layout, it compares where the items are now with where they were
//! at the previous layout. If the list changed above what's showing (stories
//! arrived, left for a tag, or a card changed height), it scrolls by the
//! difference, so the item being looked at doesn't move. This is the same
//! idea as the web's scroll anchoring.
//!
//! The scroll is corrected during layout, before anything is drawn, so no
//! frame shows the list jumped, and nothing has to be done where the list is
//! reloaded.
//!
//! The item kept in place is the `preferred` one (the open story) if it's
//! showing, otherwise the topmost one showing. If it left the list, the
//! next one showing that is still there is kept in place. At the very top of
//! the list only the preferred item is kept in place: otherwise what's new
//! above should show. A change of `view` (another feed, a search) lays the
//! list out fresh without keeping anything in place.

use iced::advanced::layout::{self, Layout};
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::{self, operation, tree, Operation, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::widget::scrollable::AbsoluteOffset;
use iced::{event, mouse, Element, Event, Length, Rectangle, Size, Vector};

pub struct KeepPlace<'a, Message, Theme, Renderer> {
    content: Element<'a, Message, Theme, Renderer>,
    view: u64,
    preferred: Option<widget::Id>,
}

/// Wraps `scrollable` (see the module docs). `view` names what the list
/// shows; `preferred` is the item to keep in place whenever it's showing.
pub fn keep_place<'a, Message, Theme, Renderer>(
    scrollable: impl Into<Element<'a, Message, Theme, Renderer>>,
    view: u64,
    preferred: Option<impl Into<widget::Id>>,
) -> KeepPlace<'a, Message, Theme, Renderer> {
    KeepPlace {
        content: scrollable.into(),
        view,
        preferred: preferred.map(Into::into),
    }
}

/// The list as it was laid out last time
#[derive(Default)]
struct State {
    view: Option<u64>,
    items: Vec<Item>,
}

/// An item's id, and its top and height within the list's content
#[derive(Debug, Clone, PartialEq)]
struct Item {
    id: widget::Id,
    top: f32,
    height: f32,
}

/// Where the list is scrolled to, and how tall its content and viewport are
#[derive(Debug, Clone, Copy, PartialEq)]
struct Scroll {
    offset: f32,
    viewport: f32,
    content: f32,
}

impl Scroll {
    fn max_offset(&self) -> f32 {
        (self.content - self.viewport).max(0.0)
    }
}

/// The offset that keeps the list in place, going from the items `before`
/// to the items `after`, or `None` if nothing needs keeping in place.
/// `scroll` is the list's current scroll, with `after`'s content height.
fn kept_offset(before: &[Item], after: &[Item], scroll: Scroll, preferred: Option<&widget::Id>) -> Option<f32> {
    let from_top = |item: &Item| item.top - scroll.offset;
    let showing = |item: &&Item| {
        let from_top = from_top(item);
        from_top < scroll.viewport && from_top + item.height > 0.0
    };
    let preferred = before.iter().filter(showing).find(|item| Some(&item.id) == preferred);
    // At the very top, what's new above shows, unless the open story is in view
    let topmost = (scroll.offset > 0.0).then(|| before.iter().filter(showing)).into_iter().flatten();

    let (old, new) = preferred
        .into_iter()
        .chain(topmost)
        .find_map(|old| Some((old, after.iter().find(|new| new.id == old.id)?)))?;
    let offset = (new.top - from_top(old)).clamp(0.0, scroll.max_offset());
    ((offset - scroll.offset).abs() >= 0.5).then_some(offset)
}

impl<'a, Message, Theme, Renderer> Widget<Message, Theme, Renderer> for KeepPlace<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(&self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        let node = self.content.as_widget().layout(&mut tree.children[0], renderer, limits);

        // The scrollable's offset doesn't change its layout, so it can be
        // corrected here, after laying out, and the frame drawn with it
        let mut measure = Measure::default();
        self.content
            .as_widget()
            .operate(&mut tree.children[0], Layout::new(&node), renderer, &mut measure);
        let Some((_, scroll)) = measure.scroll else {
            *tree.state.downcast_mut::<State>() = State::default();
            return node;
        };

        let state = tree.state.downcast_mut::<State>();
        let offset = if state.view == Some(self.view) {
            kept_offset(&state.items, &measure.items, scroll, self.preferred.as_ref())
        } else {
            None
        };
        state.view = Some(self.view);
        state.items = measure.items;

        if let Some(y) = offset {
            self.content.as_widget().operate(
                &mut tree.children[0],
                Layout::new(&node),
                renderer,
                &mut ScrollTo { y, done: false },
            );
        }
        node
    }

    fn operate(&self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
        self.content.as_widget().operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn on_event(
        &mut self,
        tree: &mut Tree,
        event: Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) -> event::Status {
        self.content.as_widget_mut().on_event(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        )
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content
            .as_widget()
            .draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, translation)
    }
}

impl<'a, Message, Theme, Renderer> From<KeepPlace<'a, Message, Theme, Renderer>> for Element<'a, Message, Theme, Renderer>
where
    Message: 'a,
    Theme: 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn from(widget: KeepPlace<'a, Message, Theme, Renderer>) -> Self {
        Element::new(widget)
    }
}

/// Finds the outermost scrollable and the containers with ids in it (not
/// looking inside them: they're the items)
#[derive(Default)]
struct Measure {
    /// The scrollable's id, and its scroll
    scroll: Option<(Option<widget::Id>, Scroll)>,
    content_top: f32,
    items: Vec<Item>,
}

impl Operation for Measure {
    fn container(
        &mut self,
        id: Option<&widget::Id>,
        bounds: Rectangle,
        operate_on_children: &mut dyn FnMut(&mut dyn Operation),
    ) {
        // Outside the scrollable, the scrollable itself, or a layout container
        let inside = self.scroll.as_ref().map(|(own, _)| own.as_ref());
        let item = id.filter(|id| inside.is_some_and(|own| own != Some(*id))).cloned();
        match item {
            Some(id) => self.items.push(Item {
                id,
                top: bounds.y - self.content_top,
                height: bounds.height,
            }),
            None => operate_on_children(self),
        }
    }

    fn scrollable(
        &mut self,
        _state: &mut dyn operation::Scrollable,
        id: Option<&widget::Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
    ) {
        if self.scroll.is_none() {
            self.content_top = content_bounds.y;
            let scroll = Scroll {
                offset: translation.y,
                viewport: bounds.height,
                content: content_bounds.height,
            };
            self.scroll = Some((id.cloned(), scroll));
        }
    }
}

/// Scrolls the outermost scrollable to `y`
struct ScrollTo {
    y: f32,
    done: bool,
}

impl Operation for ScrollTo {
    fn container(
        &mut self,
        _id: Option<&widget::Id>,
        _bounds: Rectangle,
        operate_on_children: &mut dyn FnMut(&mut dyn Operation),
    ) {
        if !self.done {
            operate_on_children(self);
        }
    }

    fn scrollable(
        &mut self,
        state: &mut dyn operation::Scrollable,
        _id: Option<&widget::Id>,
        _bounds: Rectangle,
        _content_bounds: Rectangle,
        _translation: Vector,
    ) {
        if !self.done {
            state.scroll_to(AbsoluteOffset { x: 0.0, y: self.y });
            self.done = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(list: &[(&'static str, f32)]) -> Vec<Item> {
        let mut top = 0.0;
        list.iter()
            .map(|&(name, height)| {
                let item = Item { id: widget::Id::new(name), top, height };
                top += height;
                item
            })
            .collect()
    }

    fn scroll(offset: f32) -> Scroll {
        Scroll { offset, viewport: 100.0, content: 1000.0 }
    }

    /// Stories arriving above keep the topmost one showing where it was
    #[test]
    fn new_items_above_keep_the_topmost_in_place() {
        let before = items(&[("a", 50.0), ("b", 50.0), ("c", 50.0), ("d", 50.0)]);
        let after = items(&[("new1", 50.0), ("new2", 50.0), ("a", 50.0), ("b", 50.0), ("c", 50.0), ("d", 50.0)]);
        // "b" is at the top of the viewport, 20 px of it scrolled past
        assert_eq!(kept_offset(&before, &after, scroll(70.0), None), Some(170.0));
    }

    /// At the very top, new stories show, unless the open one is in view
    #[test]
    fn at_the_top_new_items_show_unless_the_preferred_one_is_in_view() {
        let before = items(&[("a", 50.0), ("b", 50.0)]);
        let after = items(&[("new", 50.0), ("a", 50.0), ("b", 50.0)]);
        assert_eq!(kept_offset(&before, &after, scroll(0.0), None), None);
        let open = widget::Id::new("b");
        assert_eq!(kept_offset(&before, &after, scroll(0.0), Some(&open)), Some(50.0));
    }

    /// The open story stays put even when it isn't the topmost showing
    #[test]
    fn the_preferred_item_comes_first() {
        let before = items(&[("a", 50.0), ("b", 50.0), ("c", 50.0)]);
        let after = items(&[("a", 50.0), ("b", 120.0), ("c", 50.0)]);
        let open = widget::Id::new("c");
        // "c" was 50 px below the viewport's top; "b" grew by 70
        assert_eq!(kept_offset(&before, &after, scroll(50.0), Some(&open)), Some(120.0));
    }

    /// A story leaving (moved to a tag) keeps the next one showing in place
    #[test]
    fn a_removed_item_falls_back_to_the_next_showing() {
        let before = items(&[("a", 50.0), ("b", 50.0), ("c", 50.0), ("d", 50.0)]);
        let after = items(&[("a", 50.0), ("c", 50.0), ("d", 50.0)]);
        let open = widget::Id::new("b");
        // "b" was at the viewport's top, "c" 50 px below it
        assert_eq!(kept_offset(&before, &after, scroll(50.0), Some(&open)), Some(0.0));
    }

    #[test]
    fn nothing_changed_needs_no_scroll() {
        let list = items(&[("a", 50.0), ("b", 50.0), ("c", 50.0)]);
        assert_eq!(kept_offset(&list, &list, scroll(60.0), None), None);
    }
}
