//! The card a click on an author opens: their photo, the name the history
//! shows for them, their GitHub login and what their public profile says,
//! the address the commit was signed with, and a button to their profile on
//! GitHub.
//!
//! Everything on it is already known from the photo lookup: opening it asks
//! nothing of the network.

use std::sync::Arc;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::{
    AnyElement, Context, FontWeight, Image, ObjectFit, Pixels, Point, SharedString, div, img,
    prelude::*, px,
};

use super::HistoryView;
use super::cells::{history_author_initial, history_author_tint};
use super::photos::email_key;
use crate::git::Commit;
use crate::git::avatars::Account;
use crate::ui::popover;
use crate::ui::theme::Theme;

/// The card's width.
const CARD_WIDTH: f32 = 264.0;
/// The photo's diameter on the card.
const PHOTO_SIZE: f32 = 44.0;
/// The size of the card's secondary lines.
const DETAIL_TEXT: f32 = 11.0;

/// Who the card is about.
#[derive(Clone)]
pub(super) struct Profile {
    pub(super) name: SharedString,
    pub(super) email: SharedString,
    /// Their GitHub account, when GitHub placed them.
    pub(super) account: Option<Account>,
    photo: Option<Arc<Image>>,
}

impl HistoryView {
    /// Open the card for `commit`'s author at `at`.
    pub(super) fn open_profile(
        &mut self,
        commit: &Commit,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let key = email_key(&commit.author.email);
        let profile = Profile {
            name: self.author_name(commit),
            email: commit.author.email.trim().to_string().into(),
            account: self.photos.accounts.get(&key).cloned(),
            photo: self.photos.authors.get(&key).cloned(),
        };
        self.close_column_menu(cx);
        self.close_author_menu(cx);
        self.popups.profile.open((at, profile));
        cx.notify();
    }

    pub(super) fn close_profile(&mut self, cx: &mut Context<Self>) {
        self.popups
            .profile
            .dismiss(cx, |history| &mut history.popups.profile);
    }
}

/// "12 repositories · 3 followers", from what the profile gives.
fn counts(account: &Account) -> Option<String> {
    let plural = |count: u64, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    let parts: Vec<String> = [
        account
            .public_repos
            .map(|count| plural(count, "repository", "repositories")),
        account
            .followers
            .map(|count| plural(count, "follower", "followers")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// "Company · Location", from what the profile gives.
fn affiliation(account: &Account) -> Option<String> {
    let parts: Vec<&str> = [account.company.as_deref(), account.location.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The card itself.
pub(super) fn render_profile_card(
    profile: &Profile,
    theme: &Theme,
    cx: &mut Context<HistoryView>,
) -> AnyElement {
    let photo = match profile.photo.clone() {
        Some(photo) => img(photo)
            .flex_none()
            .size(px(PHOTO_SIZE))
            .rounded_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        None => div()
            .flex_none()
            .size(px(PHOTO_SIZE))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui_kit::rgb(history_author_tint(&profile.email)))
            .font_weight(FontWeight::BOLD)
            .text_color(theme.bg)
            .child(history_author_initial(&profile.name))
            .into_any_element(),
    };
    let detail = |text: String| {
        div()
            .text_size(px(DETAIL_TEXT))
            .text_color(theme.text_muted)
            .child(SharedString::from(text))
    };
    let account = profile.account.as_ref();
    let names = div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(profile.name.clone()),
        )
        .children(account.map(|account| detail(format!("@{}", account.login)).truncate()));
    let email = div()
        .truncate()
        .text_size(px(DETAIL_TEXT))
        .font_family(theme.font_mono.clone())
        .text_color(theme.text_muted)
        .child(profile.email.clone());
    popover::popover_card(theme)
        .w(px(CARD_WIDTH))
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down_out(cx.listener(|history, _, _, cx| history.close_profile(cx)))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(photo)
                .child(names),
        )
        .children(account.and_then(|account| account.bio.clone()).map(|bio| {
            div()
                .text_size(px(12.0))
                .line_clamp(3)
                .child(SharedString::from(bio))
        }))
        .children(
            account
                .and_then(affiliation)
                .map(|text| detail(text).truncate()),
        )
        .children(account.and_then(counts).map(detail))
        .when(!profile.email.is_empty(), |card| card.child(email))
        .children(account.map(|account| {
            let url = format!("https://github.com/{}", account.login);
            Button::new("history-profile-github")
                .small()
                .outline()
                .label("View on GitHub")
                .on_click(cx.listener(move |history, _, _, cx| {
                    cx.open_url(&url);
                    history.close_profile(cx);
                }))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cards_lines_come_from_what_the_profile_gives() {
        let mut account = Account {
            login: "octocat".into(),
            ..Account::default()
        };
        assert_eq!(counts(&account), None);
        assert_eq!(affiliation(&account), None);
        account.public_repos = Some(1);
        account.followers = Some(3);
        account.location = Some("Lima".into());
        assert_eq!(
            counts(&account).as_deref(),
            Some("1 repository · 3 followers")
        );
        assert_eq!(affiliation(&account).as_deref(), Some("Lima"));
        account.company = Some("@github".into());
        assert_eq!(affiliation(&account).as_deref(), Some("@github · Lima"));
    }
}
