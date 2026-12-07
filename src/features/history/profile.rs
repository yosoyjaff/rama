//! The card a click on an author opens: their photo, the name the history
//! shows for them, their GitHub login and what their public profile says,
//! the address the commit was signed with, and a button to their profile on
//! GitHub.
//!
//! The profile comes from the photo lookup. What the account has been doing
//! — the repository count and a year of contributions — is asked for the
//! first time its card opens, and fills in when it lands.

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
use crate::git::github_activity::{self, Activity, Level};
use crate::ui::popover;
use crate::ui::theme::Theme;

/// The card's width: a year of contribution weeks, and an address as long
/// as a GitHub one, fit across it.
const CARD_WIDTH: f32 = 320.0;
/// A day's square in the contribution calendar, and the gap between days.
const DAY_SIZE: f32 = 4.0;
const DAY_GAP: f32 = 1.0;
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
        let login = profile
            .account
            .as_ref()
            .map(|account| account.login.clone());
        self.close_column_menu(cx);
        self.close_author_menu(cx);
        self.popups.profile.open((at, profile));
        if let Some(login) = login {
            self.want_activity(login, cx);
        }
        cx.notify();
    }

    /// Ask GitHub what `login` has been doing, unless it is already known.
    fn want_activity(&mut self, login: String, cx: &mut Context<Self>) {
        if self.photos.activity.contains_key(&login) {
            return;
        }
        let job = cx.background_executor().spawn({
            let login = login.clone();
            async move { github_activity::activity(&login) }
        });
        self.photos.activity_task = Some(cx.spawn(async move |this, cx| {
            let Some(activity) = job.await else {
                return;
            };
            this.update(cx, |history, cx| {
                history.photos.activity.insert(login, activity);
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn close_profile(&mut self, cx: &mut Context<Self>) {
        self.popups
            .profile
            .dismiss(cx, |history| &mut history.popups.profile);
    }
}

fn plural(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// "12 repositories · 3 followers". The activity's repository count, which
/// counts private ones, is only there for the signed-in account; anyone
/// else's is the public profile's.
fn counts(account: &Account, activity: Option<&Activity>) -> Option<String> {
    let repositories = activity
        .and_then(|activity| activity.own_repositories)
        .or(account.public_repos);
    let followers = activity
        .map(|activity| activity.followers)
        .or(account.followers);
    let parts: Vec<String> = [
        repositories.map(|count| plural(count, "repository", "repositories")),
        followers.map(|count| plural(count, "follower", "followers")),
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

/// A day's colour by how busy it was: the accent, stronger by quartile.
fn day_color(level: Level, theme: &Theme) -> gpui_kit::Hsla {
    match level {
        Level::None => crate::ui::theme::ink(0.08),
        Level::FirstQuartile => theme.accent.opacity(0.35),
        Level::SecondQuartile => theme.accent.opacity(0.55),
        Level::ThirdQuartile => theme.accent.opacity(0.78),
        Level::FourthQuartile => theme.accent,
    }
}

/// The year's contributions: a total, and a square per day, a week to a
/// column.
fn calendar(activity: &Activity, theme: &Theme) -> AnyElement {
    let weeks = activity.weeks.iter().map(|week| {
        div()
            .flex()
            .flex_col()
            .gap(px(DAY_GAP))
            .children(week.iter().map(|&level| {
                div()
                    .size(px(DAY_SIZE))
                    .rounded(px(1.0))
                    .bg(day_color(level, theme))
            }))
    });
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(DETAIL_TEXT))
                .text_color(theme.text_muted)
                .child(SharedString::from(format!(
                    "{} in the last year",
                    plural(activity.contributions, "contribution", "contributions")
                ))),
        )
        .child(div().flex().gap(px(DAY_GAP)).children(weeks))
        .into_any_element()
}

/// The card itself.
pub(super) fn render_profile_card(
    profile: &Profile,
    activity: Option<&Activity>,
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
        .children(
            account
                .and_then(|account| counts(account, activity))
                .map(detail),
        )
        .children(activity.map(|activity| calendar(activity, theme)))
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
        assert_eq!(counts(&account, None), None);
        assert_eq!(affiliation(&account), None);
        account.public_repos = Some(1);
        account.followers = Some(3);
        account.location = Some("Lima".into());
        assert_eq!(
            counts(&account, None).as_deref(),
            Some("1 repository · 3 followers")
        );
        // The signed-in account's own count, private ones included, wins.
        let mine = Activity {
            own_repositories: Some(69),
            followers: 3,
            contributions: 0,
            weeks: Vec::new(),
        };
        assert_eq!(
            counts(&account, Some(&mine)).as_deref(),
            Some("69 repositories · 3 followers")
        );
        // Someone else's stays at their public profile's.
        let theirs = Activity {
            own_repositories: None,
            ..mine
        };
        assert_eq!(
            counts(&account, Some(&theirs)).as_deref(),
            Some("1 repository · 3 followers")
        );
        assert_eq!(affiliation(&account).as_deref(), Some("Lima"));
        account.company = Some("@github".into());
        assert_eq!(affiliation(&account).as_deref(), Some("@github · Lima"));
    }
}
