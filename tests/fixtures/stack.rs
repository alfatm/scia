//! The same names in several impls, each with its own comment and attributes.

/// Gives the last item first 🦀.
#[derive(Debug, Default)]
pub struct Stack<T> {
    items: Vec<T>,
}

/// Gives the first item first.
#[derive(Debug, Default)]
pub struct Queue<T> {
    items: Vec<T>,
}

pub trait Seen {
    /// How many items there are.
    fn seen(&self) -> usize;
}

impl<T: Clone> Stack<T> {
    /// Puts it on top.
    #[inline]
    pub fn push(&mut self, item: T) {
        self.items.push(item);
    }
    /// The top, for `peek` and "peek".
    #[must_use]
    pub fn peek(&self) -> Option<T> {
        self.items.last().cloned()
    }
    /// What peek gives, by its name.
    #[must_use]
    pub fn named(&self) -> (&'static str, Option<T>) {
        ("peek", self.peek()) // peek, not pop
    }
}

impl<T: Clone> Queue<T> {
    /// Puts it at the end.
    #[inline]
    pub fn push(&mut self, item: T) {
        self.items.push(item);
    }
    /// The head.
    #[must_use]
    pub fn peek(&self) -> Option<T> {
        self.items.first().cloned()
    }
}

impl<T: Clone> Seen for Stack<T> {
    /// All of the stack.
    #[inline]
    fn seen(&self) -> usize {
        self.items.len()
    }
}

impl<T: Clone> Seen for Queue<T> {
    /// All of the queue.
    #[inline]
    fn seen(&self) -> usize {
        self.items.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_gives_its_own_end() {
        let (mut stack, mut queue) = (Stack::default(), Queue::default());
        for item in [1, 2] {
            stack.push(item);
            queue.push(item);
        }
        assert_eq!((stack.peek(), queue.peek()), (Some(2), Some(1)));
        assert_eq!(stack.named(), ("peek", Some(2)));
        assert_eq!((stack.seen(), queue.seen()), (2, 2));
    }
}
