//! The pull requests a person opens from Tune or the library
//! (`kls_core::contribute`), through the forge plane, as the account signed
//! in there.

use super::propose::{Proposal, propose_file};
use crate::service::Service;
use anyhow::{Result, anyhow, bail};
use kls_core::contribute::{PullRequest, PullRequests, Route};

/// A person applied it.
const CALLER: &str = "user";

#[async_trait::async_trait]
impl PullRequests for Service {
    async fn route(&self, repo: &str) -> Result<Route> {
        let c = self.client_for(repo).await?;
        let (r, _) = c.api().repo(&c, repo, CALLER).await?;
        let me = c.api().viewer(&c, CALLER).await?;
        let login = me["login"].as_str().or(me["username"].as_str());
        Ok(Route {
            login: login
                .ok_or_else(|| anyhow!("the forge did not say who is signed in"))?
                .to_string(),
            can_push: r["permissions"]["push"] == true,
            public: r["private"] == false,
        })
    }

    async fn file(&self, repo: &str, path: &str) -> Result<Option<String>> {
        let c = self.client_for(repo).await?;
        let (r, _) = c.api().repo(&c, repo, CALLER).await?;
        let base = r["default_branch"].as_str().unwrap_or("main");
        match c.api().file_at(&c, repo, path, base, CALLER).await? {
            (_, true) => bail!("{path} is not text"),
            (text, _) => Ok(text),
        }
    }

    async fn open(&self, pr: &PullRequest) -> Result<String> {
        let c = self.client_for(&pr.repo).await?;
        let Some(((path, content), extra)) = pr.files.split_first() else {
            bail!("a pull request needs at least one file");
        };
        let p = Proposal {
            path: path.clone(),
            content: content.clone(),
            extra: extra.to_vec(),
            branch: pr.branch.clone(),
            title: pr.title.clone(),
            body: pr.body.clone(),
            message: pr.title.clone(),
            fork: pr.fork,
        };
        let v = propose_file(&c, &pr.repo, &p, CALLER).await?;
        let url = v["html_url"].as_str().or(v["web_url"].as_str());
        Ok(url.unwrap_or("the pull request").to_string())
    }
}
