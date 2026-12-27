use panespan_core::input::Action;
use panespan_core::window_keys::{translate, Layout, Posted};

pub(crate) trait KeyTarget {
    type Handle: Copy + PartialEq;

    fn bound(&self) -> bool;

    fn handle(&self) -> Self::Handle;

    fn focus(&self) -> Option<(Self::Handle, bool)>;

    fn layout(&self) -> &dyn Layout;

    fn post(&self, to: Self::Handle, message: Posted) -> bool;
}

pub(crate) fn destination<H: Copy + PartialEq>(target: H, focus: Option<(H, bool)>) -> H {
    match focus {
        Some((focused, true)) => focused,
        _ => target,
    }
}

pub(crate) fn deliver<T: KeyTarget>(enabled: bool, target: &T, actions: &[Action]) -> bool {
    if !enabled || !target.bound() {
        return false;
    }

    let Ok(messages) = translate(actions, target.layout()) else {
        return false;
    };
    if messages.is_empty() {
        return true;
    }
    let to = destination(target.handle(), target.focus());

    for message in messages {
        if !target.bound() || !target.post(to, message) {
            return false;
        }
    }
    true
}
