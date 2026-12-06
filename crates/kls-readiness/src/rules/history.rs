//! Recent commit history: your own latest commits signed, and no bad or
//! revoked signatures. Judged on your latest commit so the action closes
//! as soon as you sign going forward; older unsigned commits are listed,
//! not held against you.

use serde_json::json;

use crate::facts::Facts;
use crate::model::{Out, Remedy, Scope, Severity};

pub const SIGNATURES: &str = "history.signatures";

/// Short shas listed per finding.
const EXAMPLES: usize = 5;

pub fn eval(f: &Facts, out: &mut Out) {
    for (r, _) in f.forge_repos() {
        let me = r.git.user_email.trim().to_ascii_lowercase();
        let short = |s: &str| s.chars().take(10).collect::<String>();
        let bad: Vec<String> = r
            .commits
            .iter()
            .filter(|c| c.bad())
            .map(|c| short(&c.sha))
            .collect();
        if !bad.is_empty() {
            out.found(
                Scope::repo(SIGNATURES, &r.path, "bad"),
                Severity::High,
                format!("{} recent {} in {} {} a bad or revoked signature", bad.len(), if bad.len() == 1 { "commit" } else { "commits" }, r.path, if bad.len() == 1 { "has" } else { "have" }),
                json!({
                    "repo": r.path,
                    "commits": bad.iter().take(EXAMPLES).collect::<Vec<_>>(),
                    "count": bad.len(),
                    "why": "A bad signature means the commit changed after signing or the key was revoked.",
                }),
                vec![Remedy::command("Inspect the signatures", format!("git -C {} log --show-signature -n 20", crate::rules::q(&r.path)))],
            );
        }
        if me.is_empty() {
            continue;
        }
        let mine: Vec<_> = r
            .commits
            .iter()
            .filter(|c| c.author_email.eq_ignore_ascii_case(&me))
            .collect();
        let Some(latest) = mine.first() else { continue };
        if latest.signed() {
            continue;
        }
        let unsigned: Vec<String> = mine
            .iter()
            .filter(|c| !c.signed())
            .map(|c| short(&c.sha))
            .collect();
        out.found(
            Scope::repo(SIGNATURES, &r.path, "unsigned"),
            Severity::Medium,
            format!("Your latest commit in {} is unsigned", r.path),
            json!({
                "repo": r.path,
                "author": me,
                "unsigned": unsigned.len(),
                "ofYours": mine.len(),
                "examples": unsigned.iter().take(EXAMPLES).collect::<Vec<_>>(),
                "signingOn": r.git.commit_gpgsign,
                "why": "SLSA source integrity needs commits attributable to their author. Turn signing on (see the signing actions); new commits close this.",
            }),
            vec![Remedy::command(
                "Check which of your recent commits are signed",
                format!("git -C {} log --format='%h %G? %ae %s' -n 20", crate::rules::q(&r.path)),
            )],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::Commit;
    use crate::rules::test_util::*;

    fn c(sha: &str, email: &str, sig: &str) -> Commit {
        Commit {
            sha: sha.into(),
            author_email: email.into(),
            signature: sig.into(),
            ..Default::default()
        }
    }

    #[test]
    fn judged_on_your_latest_commit() {
        let mut a = repo("~/a", "https://github.com/x/a.git");
        a.git.user_email = "me@x.com".into();
        a.commits = vec![
            c("1111", "other@x.com", "N"),
            c("2222", "ME@x.com", "N"),
            c("3333", "me@x.com", "G"),
        ];
        let mut out = Out::default();
        eval(&facts(vec![a.clone()]), &mut out);
        assert_eq!(
            found(&out.0),
            vec![(SIGNATURES.into(), "~/a".into(), "unsigned".into())]
        );

        a.commits[1].signature = "G".into();
        let mut out = Out::default();
        eval(&facts(vec![a.clone()]), &mut out);
        assert!(out.0.is_empty());

        a.commits[0].signature = "B".into();
        let mut out = Out::default();
        eval(&facts(vec![a]), &mut out);
        assert_eq!(
            found(&out.0),
            vec![(SIGNATURES.into(), "~/a".into(), "bad".into())]
        );
    }
}
