pub(crate) mod host_service;
pub(crate) mod listing;
pub(crate) mod manager;
pub(crate) mod notify;
pub(crate) mod registry;
pub(crate) mod request_service;
pub(crate) mod schema_contract;
pub(crate) mod store;
pub(crate) mod tracker;

#[cfg(test)]
mod builtin_tests {
    #[test]
    fn every_builtin_validates_and_matches_its_registered_name() {
        for builtin in super::registry::BUILTIN_WORKFLOWS {
            let meta = xai_workflow::extract_meta(builtin.script)
                .unwrap_or_else(|e| panic!("builtin '{}' must validate: {e}", builtin.name));
            assert_eq!(
                meta.name, builtin.name,
                "registry key must equal meta.name for '{}'",
                builtin.name
            );
            assert!(
                meta.when_to_use
                    .as_deref()
                    .is_some_and(|text| !text.is_empty()),
                "builtin '{}' needs meta.when_to_use",
                builtin.name
            );
            assert!(
                !builtin.path.is_empty(),
                "builtin '{}' needs a listing path",
                builtin.name
            );
        }
    }

    fn learn_traces(args: serde_json::Value) -> xai_workflow::ValidationReport {
        let script = super::registry::BUILTIN_WORKFLOWS
            .iter()
            .find(|builtin| builtin.name == "learn-traces")
            .map(|builtin| builtin.script)
            .expect("learn-traces builtin registered");
        assert!(!script.to_lowercase().contains("python"));
        xai_workflow::validate_script(script, Some(args)).expect("the dry run finishes")
    }

    /// The dry run answers every agent call, so the script walks all of its phases.
    #[test]
    fn learn_traces_runs_from_map_to_report() {
        for (count, batch) in [(1, 10), (25, 10), (120, 10), (12, 1)] {
            let report = learn_traces(serde_json::json!({
                "run_dir": "/r", "skill_dir": "/s", "count": count, "batch": batch,
            }));
            assert_eq!(report.phases, 4);
            assert!(report.outcome_ok, "{count}/{batch}: {report:?}");
            assert!(
                report.outcome_summary.contains("/r/report.md"),
                "{count}/{batch}: {report:?}"
            );
        }
    }

    #[test]
    fn learn_traces_without_a_collected_run_names_the_skill() {
        for args in [
            serde_json::json!("{\"run_dir\": \"/r\"}"),
            serde_json::json!({}),
            serde_json::json!({ "run_dir": "/r", "skill_dir": "/s", "count": 0 }),
        ] {
            let report = learn_traces(args);
            assert!(report.outcome_summary.contains("/learn"), "{report:?}");
        }
    }

    #[test]
    fn deep_research_binds_shards_and_renders_verified_claims() {
        let script = super::registry::BUILTIN_WORKFLOWS
            .iter()
            .find(|builtin| builtin.name == "deep-research")
            .map(|builtin| builtin.script)
            .expect("deep-research builtin registered");
        assert!(script.contains("expected_ids[shard_idx]"));
        assert!(script.contains("verification_results[assigned_shard]"));
        assert!(script.contains("verified_claim_ids"));
        assert!(script.contains("**Status: Partial**"));
        assert!(!script.contains("label: \"research-reporter\""));
        assert!(script.contains("label: \"report-synthesizer\""));
        assert!(script.contains("<report-body>"));
        assert!(!script.contains("output_schema: synthesis_schema"));
        assert!(script.contains("failed citation validation"));
        assert!(script.contains("let findings_fallback"));
        assert!(script.contains("full_report += \"\\n## Sources\\n\""));
        assert!(script.contains("report: chat_report"));
        assert!(!script.contains("chat_report += \"\\n## Sources\\n\""));
    }
}
