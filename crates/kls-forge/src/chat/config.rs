//! The `chat.*` settings.

use anyhow::{Result, anyhow, bail};
use kls_core::Core;
use kls_core::github::settings;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Slack,
    Discord,
    Teams,
    GoogleChat,
}

impl App {
    pub const ALL: [App; 4] = [App::Slack, App::Discord, App::Teams, App::GoogleChat];

    /// The connector kind in the vault.
    pub fn id(self) -> &'static str {
        match self {
            App::Slack => "slack",
            App::Discord => "discord",
            App::Teams => "teams",
            App::GoogleChat => "google_chat",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            App::Slack => "Slack",
            App::Discord => "Discord",
            App::Teams => "Teams",
            App::GoogleChat => "Google Chat",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        if s.is_empty() {
            return Ok(App::Slack);
        }
        let found = Self::ALL.into_iter().find(|a| a.id() == s);
        found.ok_or_else(|| anyhow!("{}: unknown service {s:?}", settings::CHAT_APP))
    }
}

/// What a message is about, and so where it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Topic {
    Question,
    Approval,
    Failed,
    Notify,
    Finished,
}

impl Topic {
    pub const ALL: [Topic; 5] = [
        Topic::Question,
        Topic::Approval,
        Topic::Failed,
        Topic::Notify,
        Topic::Finished,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Topic::Question => "question",
            Topic::Approval => "approval",
            Topic::Failed => "failed",
            Topic::Notify => "notify",
            Topic::Finished => "finished",
        }
    }

    /// Waits for someone, so quiet hours do not hold it.
    pub fn urgent(self) -> bool {
        matches!(self, Topic::Question | Topic::Approval)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub app: App,
    pub channel: String,
    /// Topics that go elsewhere; `None` is nowhere.
    pub routes: BTreeMap<Topic, Option<String>>,
    /// Chat user id to the name shown on the forge.
    pub people: BTreeMap<String, String>,
}

fn pairs(s: &str) -> Result<Vec<(String, String)>> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => {
                Ok((a.trim().to_string(), b.trim().to_string()))
            }
            _ => bail!("{p:?}: write <id>=<name>, separated by commas"),
        })
        .collect()
}

/// `U012AB3CD=Ana, U045EF6GH=Bo`.
pub fn people(s: &str) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (id, name) in pairs(s)? {
        // Google's ids are users/123; Microsoft's are GUIDs or 29:1a_b-c.
        let ok = id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-/:_.".contains(c));
        if !ok || name.chars().any(char::is_control) {
            bail!("{id:?} is not a user id");
        }
        out.insert(id, name);
    }
    Ok(out)
}

/// `failed=C045EF6GH, finished=off`.
pub fn routes(s: &str) -> Result<BTreeMap<Topic, Option<String>>> {
    let mut out = BTreeMap::new();
    for (topic, to) in pairs(s)? {
        let Some(t) = Topic::ALL.into_iter().find(|t| t.id() == topic) else {
            let known: Vec<_> = Topic::ALL.iter().map(|t| t.id()).collect();
            bail!("{topic:?} is not one of {}", known.join(", "));
        };
        out.insert(t, (to != "off").then_some(to));
    }
    Ok(out)
}

impl Config {
    /// `None` while chat replies are off.
    pub async fn wanted(core: &Core) -> Result<Option<Self>> {
        let get = async |k: &str| -> Result<String> {
            let v = core.store().setting(k).await?.unwrap_or_default();
            Ok(v.trim().to_string())
        };
        if get(settings::CHAT_REPLIES).await? != "on" {
            return Ok(None);
        }
        let channel = get(settings::CHAT_CHANNEL).await?;
        if channel.is_empty() {
            bail!("{} is not set", settings::CHAT_CHANNEL);
        }
        Ok(Some(Self {
            app: App::parse(&get(settings::CHAT_APP).await?)?,
            channel,
            routes: routes(&get(settings::CHAT_ROUTES).await?)?,
            people: people(&get(settings::CHAT_PEOPLE).await?)?,
        }))
    }

    /// The channel a new thread about `t` starts in. A run that merely
    /// finished starts one only when routed.
    pub fn channel_for(&self, t: Topic) -> Option<&str> {
        match self.routes.get(&t) {
            Some(to) => to.as_deref(),
            None if t == Topic::Finished => None,
            None => Some(&self.channel),
        }
    }
}
