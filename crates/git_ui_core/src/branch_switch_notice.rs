use gpui::{App, ClickEvent, SharedString, Window};
use ui::{InlineNotice, LinkText, NoticeKind};

type Handler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// What the inline "uncommitted changes" choice in the branch picker does. Previews pass `None`.
pub struct BranchSwitchHandlers {
    pub switch_anyway: Handler,
    pub stash_and_switch: Handler,
    pub cancel: Handler,
}

pub fn uncommitted_changes_message(count: usize) -> SharedString {
    if count == 1 {
        ui_text::text!("You have 1 uncommitted change. Switching keeps it on the new branch.")
    } else {
        ui_text::text!(
            "You have {count} uncommitted changes. Switching keeps them on the new branch.",
            count = count
        )
    }
}

/// The choice shown inside the branch picker (never a modal) when the working tree is dirty.
pub fn branch_switch_notice(count: usize, handlers: Option<BranchSwitchHandlers>) -> InlineNotice {
    let mut switch_anyway = LinkText::new("branch-switch-anyway", ui_text::text!("Switch anyway"));
    let mut stash_and_switch = LinkText::new(
        "branch-stash-and-switch",
        ui_text::text!("Stash and switch"),
    );
    let mut cancel = LinkText::new("branch-switch-cancel", ui_text::text!("Cancel"));
    if let Some(handlers) = handlers {
        switch_anyway = switch_anyway.on_click(handlers.switch_anyway);
        stash_and_switch = stash_and_switch.on_click(handlers.stash_and_switch);
        cancel = cancel.on_click(handlers.cancel);
    }
    InlineNotice::new(NoticeKind::Warning, uncommitted_changes_message(count))
        .action(switch_anyway)
        .action(stash_and_switch)
        .action(cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_follows_the_card_and_pluralises() {
        assert_eq!(
            uncommitted_changes_message(4).as_ref(),
            "You have 4 uncommitted changes. Switching keeps them on the new branch."
        );
        assert_eq!(
            uncommitted_changes_message(1).as_ref(),
            "You have 1 uncommitted change. Switching keeps it on the new branch."
        );
    }
}
