//! `CommandResponseTracker` (26.3, `CommandResponseTracker`): the
//! per-target bookkeeping behind the success line of commands that act on
//! several targets (`/recipe`, `/give`, `/effect`, ...). Each target is tracked
//! with the value it changed by; the reply names the one target when exactly
//! one counts (`dispatch`, `CommandResponseTracker`), else the
//! count of counting targets. Zero counting targets is the caller's error
//! (`Messages.throwIfZero`, `CommandResponseTracker`).

use mc_protocol::text::Text;

/// `CommandResponseTracker.ElementType` (`CommandResponseTracker`): which
/// targets count toward the reply. `NonZero` is the default of
/// `sendFeedback(source, broadcast, messages)` (`CommandResponseTracker`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementType {
    Any,
    NonZero,
}

/// `CommandResponseTracker<Element>` (`CommandResponseTracker`).
#[derive(Clone, Debug)]
pub struct ResponseTracker<E> {
    total_value: i32,
    only_element: Option<E>,
    element_count: usize,
    only_non_zero: Option<E>,
    non_zero_count: usize,
}

impl<E: Clone> Default for ResponseTracker<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Clone> ResponseTracker<E> {
    /// `CommandResponseTracker.create()` (`CommandResponseTracker`).
    pub fn new() -> Self {
        Self { total_value: 0, only_element: None, element_count: 0, only_non_zero: None, non_zero_count: 0 }
    }

    /// `track(element, value)` (`CommandResponseTracker`). A
    /// boolean result is `track(element, value as i32)`; a plain track is value 1.
    pub fn track(&mut self, element: E, value: i32) {
        self.total_value += value;
        self.element_count += 1;
        self.only_element = if self.element_count == 1 { Some(element.clone()) } else { None };
        if value != 0 {
            self.non_zero_count += 1;
            self.only_non_zero = if self.non_zero_count == 1 { Some(element) } else { None };
        }
    }

    /// `totalValue()` (`CommandResponseTracker`).
    pub fn total_value(&self) -> i32 {
        self.total_value
    }

    /// The number of targets counting under `ty` (`elementCount`).
    pub fn count(&self, ty: ElementType) -> usize {
        match ty {
            ElementType::Any => self.element_count,
            ElementType::NonZero => self.non_zero_count,
        }
    }

    /// `dispatch(elementType, dispatch)` (`CommandResponseTracker`):
    /// `single` with the lone counting target when there is exactly one, else
    /// `multiple` with the counting-target count. Both get the total value.
    pub fn dispatch(
        &self,
        ty: ElementType,
        single: impl FnOnce(&E, i32) -> Text,
        multiple: impl FnOnce(usize, i32) -> Text,
    ) -> Text {
        let first = match ty {
            ElementType::Any => self.only_element.as_ref(),
            ElementType::NonZero => self.only_non_zero.as_ref(),
        };
        match first {
            Some(e) => single(e, self.total_value),
            None => multiple(self.count(ty), self.total_value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ElementType, ResponseTracker};
    use mc_protocol::text::Text;

    fn describe(t: &ResponseTracker<i32>, ty: ElementType) -> String {
        t.dispatch(
            ty,
            |e, total| Text::literal(format!("single {e} {total}")),
            |n, total| Text::literal(format!("multiple {n} {total}")),
        )
        .to_plain()
    }

    /// One counting target names it; zero-valued targets do not count under NonZero.
    #[test]
    fn single_non_zero_target_is_named() {
        let mut t = ResponseTracker::new();
        t.track(1, 3);
        t.track(2, 0);
        assert_eq!(t.total_value(), 3);
        assert_eq!(t.count(ElementType::NonZero), 1);
        assert_eq!(describe(&t, ElementType::NonZero), "single 1 3");
        assert_eq!(describe(&t, ElementType::Any), "multiple 2 3");
    }

    /// Several counting targets give the NonZero count, not the tracked count.
    #[test]
    fn multiple_counts_only_non_zero_under_non_zero() {
        let mut t = ResponseTracker::new();
        t.track(1, 2);
        t.track(2, 0);
        t.track(3, 5);
        assert_eq!(t.total_value(), 7);
        assert_eq!(describe(&t, ElementType::NonZero), "multiple 2 7");
        assert_eq!(describe(&t, ElementType::Any), "multiple 3 7");
    }

    /// No counting target: the caller's `throwIfZero` checks this count.
    #[test]
    fn all_zero_has_zero_non_zero_count() {
        let mut t = ResponseTracker::new();
        t.track(1, 0);
        assert_eq!(t.count(ElementType::NonZero), 0);
        assert_eq!(describe(&t, ElementType::NonZero), "multiple 0 0");
    }
}
