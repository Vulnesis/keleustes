-- What each repository is built with (languages, manifests, IaC, test
-- suites, linters, scanner config, git hooks, clouds), and each machine's
-- Package and AI Firewall and cloud wiring (docs/readiness.md). JSON, read
-- by the readiness rules and the recommender.
ALTER TABLE readiness_repos ADD COLUMN context_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE readiness_hosts ADD COLUMN machine_json TEXT NOT NULL DEFAULT '{}';
