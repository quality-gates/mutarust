//! Public support for the `mutarust` command.

macro_rules! skip_non_expression_syntax {
    () => {
        fn visit_pat(&mut self, _pattern: &'ast syn::Pat) {}

        fn visit_type(&mut self, _kind: &'ast syn::Type) {}

        fn visit_generic_argument(&mut self, argument: &'ast syn::GenericArgument) {
            if !matches!(
                argument,
                syn::GenericArgument::Const(_) | syn::GenericArgument::AssocConst(_)
            ) {
                syn::visit::visit_generic_argument(self, argument);
            }
        }
    };
}

mod baseline;
mod blacklist;
mod concurrency_selection;
mod configuration;
mod control_flow;
mod coverage;
mod discovery;
mod error_panic_cleanup;
mod evidence;
mod execution;
mod expression;
mod filter;
mod fused_mutators;
mod git;
mod mutator;
mod progress;
mod report;
mod return_value;
mod schemata;
mod suppression;
mod value;
mod workspace_snapshot;

pub use baseline::Baseline;
pub use blacklist::{Blacklist, MutationChecksum};
pub use configuration::{CommandSettings, Configuration, ConfigurationError};
pub use discovery::{SourceError, find_rust_sources};
pub use evidence::{MutationEvidence, StableMutantId, mutation_evidence};
pub use execution::{
    CoverageControls, DEFAULT_TEST_TIMEOUT, DisplayFilter, ExecutionControls, GitDiffControls,
    MutationResult, MutationRun, MutationState, MutatorSummary, RunError, TestExecution,
    WorkerLimit, run_for_test, run_mutation_tests, run_mutation_tests_with_controls,
    run_mutation_tests_with_test_execution, run_mutation_tests_with_timeout,
    run_mutation_tests_with_timeout_for_mutant,
    run_mutation_tests_with_timeout_for_mutant_and_filters,
};
pub use filter::SourceFilters;
pub use mutator::{Mutation, Mutator, Registry, RegistryBuilder, RegistryError};
pub use report::{
    AGENTIC_REMINDER, AGENTIC_REPORT_FILE_NAME, AgenticJsonReport, AgenticMutant, AgenticReport,
    AgenticReportInput, COMPACT_SUMMARY_FILE_NAME, FULL_REPORT_FILE_NAME, FullJsonReport,
    FullReport, GITLAB_REPORT_FILE_NAME, GitLabIssue, GitLabLines, GitLabLocation,
    GithubAnnotations, GitlabReport, HTML_REPORT_FILE_NAME, HtmlReport, Rendered, Report,
    ReportContext, ReportMetadata, ReportMutant, ReportMutator, ReportMutatorStats, ReportStats,
    SummaryJsonReport, agentic_report, compact_summary, full_report, github_annotations,
    gitlab_report, html_report, write_agentic_report, write_all, write_compact_summary,
    write_full_report, write_gitlab_report, write_html_report,
};

/// The package version for the installed command.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
