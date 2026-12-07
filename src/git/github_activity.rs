//! What a GitHub account has been doing: how many repositories it owns, its
//! followers, and its contributions over the last year, day by day — the
//! calendar GitHub draws on a profile.
//!
//! One GraphQL query, which GitHub only answers with a token: the one
//! [`super::avatars`] already sends, from the environment or the `gh` CLI.
//! The repository count is only kept for the token's own account, where it
//! includes the private ones; anyone else's is left to their public profile.
//! Without a token, or offline, there is no answer, and the author's card
//! goes without it.

use std::time::Duration;

/// How busy a day was, in GitHub's quartiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Level {
    None,
    FirstQuartile,
    SecondQuartile,
    ThirdQuartile,
    FourthQuartile,
}

/// An account's activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// Repositories it owns, private ones included: only for the account
    /// the token belongs to.
    pub own_repositories: Option<u64>,
    pub followers: u64,
    /// Contributions in the last year.
    pub contributions: u64,
    /// The year's days, a week to a column, Sunday first. The first and
    /// last weeks may be short.
    pub weeks: Vec<Vec<Level>>,
}

const QUERY: &str = "query($login:String!){viewer{login} user(login:$login){\
login repositories(ownerAffiliations:OWNER){totalCount} followers{totalCount} \
contributionsCollection{contributionCalendar{totalContributions \
weeks{contributionDays{contributionLevel}}}}}}";

/// The most an answer may weigh: a year of days is a few kilobytes.
const ANSWER_LIMIT: u64 = 1 << 20;

/// `login`'s activity, or `None` without a token, offline, or for an
/// account GitHub does not know.
pub fn activity(login: &str) -> Option<Activity> {
    let token = super::avatars::github_token()?;
    let body = serde_json::to_vec(&serde_json::json!({
        "query": QUERY,
        "variables": { "login": login },
    }))
    .ok()?;
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .new_agent();
    let mut response = agent
        .post("https://api.github.com/graphql")
        .header("User-Agent", crate::APP_NAME)
        .header("Authorization", &format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
        .ok()?;
    if response.status() != 200 {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(ANSWER_LIMIT)
        .read_to_vec()
        .ok()?;
    parse(&bytes)
}

fn parse(bytes: &[u8]) -> Option<Activity> {
    let answer: Answer = serde_json::from_slice(bytes).ok()?;
    let data = answer.data?;
    let user = data.user?;
    let own = data
        .viewer
        .is_some_and(|viewer| viewer.login.eq_ignore_ascii_case(&user.login));
    let calendar = user.contributions_collection.contribution_calendar;
    Some(Activity {
        own_repositories: own.then_some(user.repositories.total_count),
        followers: user.followers.total_count,
        contributions: calendar.total_contributions,
        weeks: calendar
            .weeks
            .into_iter()
            .map(|week| {
                week.contribution_days
                    .into_iter()
                    .map(|day| day.contribution_level)
                    .collect()
            })
            .collect(),
    })
}

#[derive(serde::Deserialize)]
struct Answer {
    data: Option<Data>,
}

#[derive(serde::Deserialize)]
struct Data {
    viewer: Option<Viewer>,
    user: Option<User>,
}

#[derive(serde::Deserialize)]
struct Viewer {
    login: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    login: String,
    repositories: Count,
    followers: Count,
    contributions_collection: Collection,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: u64,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Collection {
    contribution_calendar: Calendar,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Calendar {
    total_contributions: u64,
    weeks: Vec<Week>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Week {
    contribution_days: Vec<Day>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Day {
    contribution_level: Level,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_reads_into_counts_and_weeks() {
        let answer = br#"{"data":{"viewer":{"login":"Me"},"user":{
            "login":"me",
            "repositories":{"totalCount":69},
            "followers":{"totalCount":2},
            "contributionsCollection":{"contributionCalendar":{
                "totalContributions":204,
                "weeks":[
                    {"contributionDays":[{"contributionLevel":"NONE"}]},
                    {"contributionDays":[
                        {"contributionLevel":"FIRST_QUARTILE"},
                        {"contributionLevel":"FOURTH_QUARTILE"}
                    ]}
                ]
            }}
        }}}"#;
        let activity = parse(answer).expect("parses");
        // The token's own account: its private repositories count.
        assert_eq!(activity.own_repositories, Some(69));
        assert_eq!(activity.followers, 2);
        assert_eq!(activity.contributions, 204);
        assert_eq!(
            activity.weeks,
            vec![
                vec![Level::None],
                vec![Level::FirstQuartile, Level::FourthQuartile]
            ]
        );
    }

    #[test]
    fn someone_elses_repositories_are_not_kept() {
        let answer = br#"{"data":{"viewer":{"login":"me"},"user":{
            "login":"octocat",
            "repositories":{"totalCount":8},
            "followers":{"totalCount":1},
            "contributionsCollection":{"contributionCalendar":{
                "totalContributions":0,"weeks":[]
            }}
        }}}"#;
        assert_eq!(parse(answer).expect("parses").own_repositories, None);
    }

    #[test]
    fn an_unknown_account_is_no_answer() {
        assert_eq!(parse(br#"{"data":{"user":null}}"#), None);
        assert_eq!(parse(br#"{"errors":[{"message":"bad"}]}"#), None);
        assert_eq!(parse(b"not json"), None);
    }
}
