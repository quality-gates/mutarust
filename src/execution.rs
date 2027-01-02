use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::env;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cargo_metadata::{Metadata, MetadataCommand, Target, TargetKind};

#[cfg(any(unix, windows))]
use std::sync::atomic::AtomicBool;

use crate::blacklist::Blacklist;
use crate::coverage::{CoverageMap, PerTestCoverageMap, TestIdentity, TestTarget, parse_lcov};
use crate::discovery::{
    find_rust_sources_with_metadata, take_cached_source, target_seed_directories,
};
use crate::evidence::{
    EvidencePlanInput, MutationEvidence, SourceLines, StableMutantId, plan_candidate_evidence,
    portable_path_str,
};
use crate::filter::{SourceFilter, SourceFilters};
use crate::fused_mutators::{FUSED_COUNT, collect_fused_mutations, fused_slot};
use crate::git::ChangedLines;
use crate::progress::{ProgressCounters, ProgressMonitor};
use crate::schemata::{
    ACTIVE_MUTANT_VARIABLE, CompiledTestExecutable, RewrittenSource, SourceEdit,
    inspect_schemata_workspace, parse_cargo_json_messages, prune_from_errors, rewrite_source,
};
use crate::workspace_snapshot::{WorkspaceSnapshot, create_scratch_file, write_scratch_file};
use crate::{Mutation, Registry, SourceError};

static NEXT_TEMPORARY_WORKSPACE: AtomicU64 = AtomicU64::new(0);
static MUTATION_RUN_LOCK: Mutex<()> = Mutex::new(());
#[cfg(any(unix, windows))]
static MUTATION_RUN_INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// The fixed test timeout for a mutation run without a timeout option.
pub const DEFAULT_TEST_TIMEOUT: Duration = Duration::from_secs(60);

/// A complete mutation test run.
pub struct MutationRun {
    results: Vec<MutationResult>,
    has_coverage: bool,
}

impl MutationRun {
    /// Builds a run from completed results for report tests.
    pub(crate) fn for_test(results: Vec<MutationResult>, has_coverage: bool) -> Self {
        Self {
            results,
            has_coverage,
        }
    }

    /// Returns the result for each generated mutant.
    pub fn results(&self) -> &[MutationResult] {
        &self.results
    }

    /// Returns the number of killed mutants.
    pub fn killed(&self) -> usize {
        self.count(MutationState::Killed)
    }

    /// Returns the number of escaped mutants.
    pub fn escaped(&self) -> usize {
        self.count(MutationState::Escaped)
    }

    /// Returns the number of errored mutants.
    pub fn errored(&self) -> usize {
        self.count(MutationState::Errored)
    }

    /// Returns the number of mutants with no test coverage.
    pub fn not_covered(&self) -> usize {
        self.count(MutationState::NotCovered)
    }

    /// Returns the number of mutants that Mutarust did not run.
    pub fn skipped(&self) -> usize {
        self.count(MutationState::Skipped)
    }

    /// Returns the number of generated mutants.
    pub fn total(&self) -> usize {
        self.results.len()
    }

    /// Returns the total mutation score as a ratio from zero to one.
    pub fn mutation_score(&self) -> f64 {
        let scored = self.killed() + self.errored() + self.skipped();
        if self.total() == 0 {
            0.0
        } else {
            scored as f64 / self.total() as f64
        }
    }

    /// Returns the covered-code mutation score as a ratio from zero to one.
    pub fn covered_mutation_score(&self) -> f64 {
        if !self.has_coverage {
            return 0.0;
        }
        let covered = self.total().saturating_sub(self.not_covered());
        if covered == 0 {
            0.0
        } else {
            (self.killed() + self.errored() + self.skipped()) as f64 / covered as f64
        }
    }

    /// Returns true when this run collected a valid normal coverage map.
    pub fn has_coverage(&self) -> bool {
        self.has_coverage
    }

    /// Returns sorted result counts for each mutator.
    pub fn mutator_summaries(&self) -> Vec<MutatorSummary> {
        let mut summaries = BTreeMap::new();
        for result in &self.results {
            if result.state == MutationState::NotCovered {
                continue;
            }
            let summary = summaries
                .entry(result.mutator.clone())
                .or_insert_with(|| MutatorSummary::new(&result.mutator));
            summary.record(result.state);
        }
        summaries.into_values().collect()
    }

    fn count(&self, expected: MutationState) -> usize {
        self.results
            .iter()
            .filter(|result| result.state == expected)
            .count()
    }
}

/// Builds a mutation run from results for testing.
pub fn run_for_test(results: Vec<MutationResult>, has_coverage: bool) -> MutationRun {
    MutationRun::for_test(results, has_coverage)
}

/// The result of testing one mutant.
pub struct MutationResult {
    /// The source file name relative to the isolated workspace layout.
    pub source: PathBuf,
    /// The workspace root directory the source path resolves against.
    pub source_root: PathBuf,
    /// The stable ID for this source change.
    pub stable_id: String,
    /// The checksum that `--blacklist` matches to accept this mutant.
    pub blacklist_checksum: String,
    /// The source line where this mutation begins.
    pub line: usize,
    /// The stable name of the mutator that produced this mutant.
    pub mutator: String,
    /// The unified source diff for this mutant.
    pub diff: String,
    /// The mutation test result state.
    pub state: MutationState,
    /// The error detail when Mutarust could not complete the test run.
    pub error: Option<String>,
}

/// Sorted result counts for one mutator.
pub struct MutatorSummary {
    /// The stable name of the mutator.
    pub mutator: String,
    /// The count of killed and errored mutants.
    pub killed: usize,
    /// The count of escaped mutants.
    pub escaped: usize,
    /// The count of skipped mutants.
    pub skipped: usize,
    /// The count of all mutants except not-covered mutants.
    pub total: usize,
}

impl MutatorSummary {
    fn new(mutator: &str) -> Self {
        Self {
            mutator: mutator.to_owned(),
            killed: 0,
            escaped: 0,
            skipped: 0,
            total: 0,
        }
    }

    fn record(&mut self, state: MutationState) {
        self.total += 1;
        match state {
            MutationState::Generated => {}
            MutationState::Killed | MutationState::Errored => self.killed += 1,
            MutationState::Escaped => self.escaped += 1,
            MutationState::Skipped => self.skipped += 1,
            MutationState::NotCovered => {}
        }
    }
}

/// The classification of one mutation test result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MutationState {
    /// Mutarust wrote the mutant without running a test command.
    Generated,
    /// Tests detected the mutant.
    Killed,
    /// Tests did not detect the mutant.
    Escaped,
    /// Mutarust could not complete the mutant test run.
    Errored,
    /// No selected test covers the mutant.
    NotCovered,
    /// Mutarust did not run the mutant.
    Skipped,
}

impl fmt::Display for MutationState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Generated => formatter.write_str("generated"),
            Self::Killed => formatter.write_str("killed"),
            Self::Escaped => formatter.write_str("escaped"),
            Self::Errored => formatter.write_str("errored"),
            Self::NotCovered => formatter.write_str("not covered"),
            Self::Skipped => formatter.write_str("skipped"),
        }
    }
}

/// Describes a mutation run setup failure.
#[derive(Debug)]
pub struct RunError {
    message: String,
}

impl fmt::Display for RunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RunError {}

/// Test-command settings for one mutation run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CargoTestProfile {
    Default,
    SchemataFast,
}

#[derive(Clone, Debug)]
pub struct TestExecution {
    command: TestCommand,
    recursive: bool,
    verbose: bool,
    debug: bool,
    cargo_flags: Vec<String>,
    /// Caps `cargo` parallel jobs for each mutation worker.
    build_jobs: Option<NonZeroUsize>,
    cargo_profile: CargoTestProfile,
}

impl TestExecution {
    /// Uses the built-in Cargo test command.
    pub fn cargo() -> Self {
        Self {
            command: TestCommand::Cargo,
            recursive: false,
            verbose: false,
            debug: false,
            cargo_flags: Vec::new(),
            build_jobs: None,
            cargo_profile: CargoTestProfile::Default,
        }
    }

    /// Uses the built-in Cargo test command with its selected controls.
    pub fn cargo_with_options(
        recursive: bool,
        cargo_flags: Vec<String>,
        verbose: bool,
        debug: bool,
    ) -> Self {
        Self {
            command: TestCommand::Cargo,
            recursive,
            verbose,
            debug,
            cargo_flags,
            build_jobs: None,
            cargo_profile: CargoTestProfile::Default,
        }
    }

    /// Uses a shell-quoted custom command for each mutant.
    pub fn custom(
        command: &str,
        recursive: bool,
        verbose: bool,
        debug: bool,
    ) -> Result<Self, RunError> {
        Ok(Self {
            command: TestCommand::Custom(CustomCommand::parse(command)?),
            recursive,
            verbose,
            debug,
            cargo_flags: Vec::new(),
            build_jobs: None,
            cargo_profile: CargoTestProfile::Default,
        })
    }

    fn uses_cargo(&self) -> bool {
        matches!(self.command, TestCommand::Cargo)
    }

    /// Describes the configured command for a diagnostic message.
    ///
    /// Reports only the configured program and arguments, never the process
    /// environment, since inherited environment variables may hold secrets.
    fn command_description(&self) -> String {
        match &self.command {
            TestCommand::Cargo => {
                let mut parts = vec!["cargo".to_owned(), "test".to_owned()];
                if self.recursive {
                    parts.push("--workspace".to_owned());
                }
                parts.extend(self.cargo_flags.iter().cloned());
                parts.join(" ")
            }
            TestCommand::Custom(command) => command.arguments.join(" "),
        }
    }
}

/// Execution controls that apply to a complete mutation run.
#[derive(Clone, Debug, Default)]
pub struct ExecutionControls {
    /// Lists generated mutants without writing files or running tests.
    pub dry_run: bool,
    /// Writes generated mutants without running tests.
    pub no_exec: bool,
    /// Keeps mutation workspaces for inspection.
    pub keep_temporary: bool,
    /// Multiplies the longest clean Cargo test duration to select a timeout.
    pub timeout_coefficient: Option<f64>,
    /// Limits the number of concurrent Cargo mutation jobs.
    pub workers: WorkerLimit,
    /// Selects LLVM coverage collection and per-test selection.
    pub coverage: CoverageControls,
    /// Selects mutations from lines changed from a Git comparison base.
    pub git_diff: GitDiffControls,
    /// Reads accepted mutation checksums from these files.
    pub blacklist_files: Vec<PathBuf>,
    /// Shows a live progress line on standard error while mutants run.
    pub progress: bool,
    /// Selects which mutation results the run prints, including under `--debug`.
    pub filter: DisplayFilter,
}

/// Selects which mutation results a run prints to standard output.
///
/// The precedence, from strongest to weakest, is: `silent` hides every
/// result; otherwise an explicit `output_statuses` filter decides visibility
/// per state; otherwise `quiet` shows only escaped mutants; otherwise every
/// result is visible.
#[derive(Clone, Debug, Default)]
pub struct DisplayFilter {
    pub silent: bool,
    pub quiet: bool,
    pub output_statuses: Option<String>,
}

impl DisplayFilter {
    pub fn shows(&self, state: MutationState) -> bool {
        if self.silent {
            return false;
        }
        if let Some(statuses) = &self.output_statuses {
            return statuses.contains(state_letter(state));
        }
        if self.quiet {
            return state == MutationState::Escaped;
        }
        true
    }
}

fn state_letter(state: MutationState) -> char {
    match state {
        MutationState::Killed => 'k',
        MutationState::Escaped => 'e',
        MutationState::Skipped => 's',
        MutationState::NotCovered => 'n',
        MutationState::Errored => 'x',
        MutationState::Generated => 'g',
    }
}

/// Git changed-line controls that apply to a complete mutation run.
#[derive(Clone, Debug, Default)]
pub struct GitDiffControls {
    /// Limits mutations to changed production lines.
    pub enabled: bool,
    /// Sets the Git base ref. The default is `origin/HEAD`, then the current branch.
    pub base: Option<String>,
}

/// LLVM coverage controls that apply to a complete mutation run.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoverageControls {
    /// Collects line coverage and skips mutants on uncovered source lines.
    pub enabled: bool,
    /// Runs only tests that cover the mutated source line when possible.
    pub per_test: bool,
}

/// A positive limit for concurrent Cargo mutation jobs.
#[derive(Clone, Copy, Debug)]
pub struct WorkerLimit(NonZeroUsize);

impl WorkerLimit {
    /// Creates a worker limit when `workers` is greater than zero.
    pub fn new(workers: usize) -> Option<Self> {
        NonZeroUsize::new(workers).map(Self)
    }

    /// Returns the configured number of workers.
    pub fn get(self) -> usize {
        self.0.get()
    }
}

impl Default for WorkerLimit {
    fn default() -> Self {
        Self(std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN))
    }
}

#[derive(Clone, Debug)]
enum TestCommand {
    Cargo,
    Custom(CustomCommand),
}

#[derive(Clone, Debug)]
struct CustomCommand {
    arguments: Vec<String>,
}

impl CustomCommand {
    fn parse(command: &str) -> Result<Self, RunError> {
        let arguments = shell_words::split(command)
            .map_err(|error| run_error(format!("could not parse custom command: {error}")))?;
        let Some(program) = arguments.first() else {
            return Err(run_error("custom command must not be empty"));
        };
        validate_custom_program(program)?;
        Ok(Self { arguments })
    }
}

fn validate_custom_program(program: &str) -> Result<(), RunError> {
    let path = Path::new(program);
    let available = if path.components().count() > 1 {
        custom_program_is_available(path)
    } else {
        env::var_os("PATH").is_some_and(|paths| {
            env::split_paths(&paths)
                .any(|directory| custom_program_is_available(&directory.join(program)))
        })
    };
    if available {
        Ok(())
    } else {
        Err(run_error(format!(
            "could not run custom command: program not found: {program}"
        )))
    }
}

fn custom_program_is_available(path: &Path) -> bool {
    if path.is_file() {
        return custom_program_is_executable(path);
    }
    #[cfg(windows)]
    {
        return path.extension().is_none() && windows_path_program_is_available(path);
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(unix)]
fn custom_program_is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn custom_program_is_executable(_path: &Path) -> bool {
    true
}

#[cfg(windows)]
fn windows_path_program_is_available(path: &Path) -> bool {
    let extensions =
        env::var_os("PATHEXT").unwrap_or_else(|| std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD"));
    extensions
        .to_string_lossy()
        .split(';')
        .map(str::trim)
        .filter(|extension| !extension.is_empty())
        .map(|extension| path.with_extension(extension.trim_start_matches('.')))
        .any(|path| path.is_file())
}

/// Runs each generated mutant in an isolated copy of its Cargo workspace.
pub fn run_mutation_tests(
    targets: &[String],
    registry: &Registry,
) -> Result<MutationRun, RunError> {
    run_mutation_tests_with_timeout(targets, registry, DEFAULT_TEST_TIMEOUT)
}

/// Runs each generated mutant with a fixed test timeout.
pub fn run_mutation_tests_with_timeout(
    targets: &[String],
    registry: &Registry,
    timeout: Duration,
) -> Result<MutationRun, RunError> {
    run_mutation_tests_with_timeout_for_mutant(targets, registry, timeout, None)
}

/// Runs all mutants, or one stable mutant ID, with a fixed test timeout.
pub fn run_mutation_tests_with_timeout_for_mutant(
    targets: &[String],
    registry: &Registry,
    timeout: Duration,
    stable_id: Option<&str>,
) -> Result<MutationRun, RunError> {
    let names = registry.names().map(str::to_owned).collect::<Vec<_>>();
    let filters = SourceFilters::new(&[], &[], None, &names).map_err(run_error)?;
    run_mutation_tests_with_timeout_for_mutant_and_filters(
        targets, registry, timeout, stable_id, &filters,
    )
}

/// Runs mutants in the selected source scope with a fixed test timeout.
pub fn run_mutation_tests_with_timeout_for_mutant_and_filters(
    targets: &[String],
    registry: &Registry,
    timeout: Duration,
    stable_id: Option<&str>,
    filters: &SourceFilters,
) -> Result<MutationRun, RunError> {
    run_mutation_tests_with_test_execution(
        targets,
        registry,
        timeout,
        stable_id,
        filters,
        &TestExecution::cargo(),
    )
}

/// Runs mutants with the selected test command and source scope.
pub fn run_mutation_tests_with_test_execution(
    targets: &[String],
    registry: &Registry,
    timeout: Duration,
    stable_id: Option<&str>,
    filters: &SourceFilters,
    execution: &TestExecution,
) -> Result<MutationRun, RunError> {
    run_mutation_tests_with_controls(
        targets,
        registry,
        timeout,
        stable_id,
        filters,
        execution,
        &ExecutionControls::default(),
    )
}

/// Runs mutants with the selected test command and execution controls.
pub fn run_mutation_tests_with_controls(
    targets: &[String],
    registry: &Registry,
    timeout: Duration,
    stable_id: Option<&str>,
    filters: &SourceFilters,
    execution: &TestExecution,
    controls: &ExecutionControls,
) -> Result<MutationRun, RunError> {
    validate_adaptive_timeout(execution, controls)?;
    let _run_lock = MUTATION_RUN_LOCK
        .lock()
        .map_err(|_| run_error("could not start mutation run after a previous panic"))?;
    let _interrupt_guard = prepare_interrupt_handling()?;
    let changed_lines = controls
        .git_diff
        .enabled
        .then(|| {
            let seeds = target_seed_directories(targets);
            ChangedLines::load(controls.git_diff.base.as_deref(), &seeds)
        })
        .transpose()
        .map_err(run_error)?;
    let mut blacklist = Blacklist::load(&controls.blacklist_files).map_err(run_error)?;
    let mut plan = selected_mutation_plan(
        mutation_plan(
            targets,
            registry,
            filters,
            changed_lines.as_ref(),
            &mut blacklist,
        )?,
        stable_id,
    )?;
    stop_if_interrupted()?;
    if controls.git_diff.enabled && plan.candidates.is_empty() {
        return Ok(MutationRun {
            results: Vec::new(),
            has_coverage: false,
        });
    }
    if controls.dry_run {
        return Ok(MutationRun {
            results: plan.candidates.iter().map(generated_result).collect(),
            has_coverage: false,
        });
    }
    // A coefficient also budgets every Cargo run before the clean duration is
    // known: coverage collection and the clean suite itself.
    let early_budget = adaptive_timeout(timeout, controls.timeout_coefficient, timeout);
    let coverage = collect_coverage(&plan.workspaces, early_budget, execution, controls)?;
    apply_coverage_selection(&mut plan.candidates, &coverage);
    let counters = Arc::new(ProgressCounters::new());
    let monitor = controls
        .progress
        .then(|| ProgressMonitor::start(Arc::clone(&counters)));
    let results =
        match try_run_with_schemata(plan, timeout, early_budget, execution, controls, &counters)? {
            SchemataRunOutcome::Done(results) => results,
            SchemataRunOutcome::Fallback(plan) => {
                let (timeout, warm) = if controls.no_exec || !execution.uses_cargo() {
                    (timeout, WarmBuilds::default())
                } else {
                    let clean = test_clean_workspaces(&plan.workspaces, early_budget, execution)?;
                    (
                        adaptive_timeout(timeout, controls.timeout_coefficient, clean.duration),
                        clean.warm,
                    )
                };
                test_candidates(
                    plan.candidates,
                    timeout,
                    execution,
                    controls,
                    &counters,
                    &warm,
                )?
            }
        };
    drop(monitor);
    Ok(MutationRun {
        results,
        has_coverage: coverage.has_normal_coverage(),
    })
}

#[derive(Default)]
struct CoverageSelection {
    normal: Option<CoverageMap>,
    per_test: Option<PerTestCoverageMap>,
}

impl CoverageSelection {
    fn has_normal_coverage(&self) -> bool {
        self.normal.is_some()
    }
}

fn apply_coverage_selection(candidates: &mut [MutationCandidate], coverage: &CoverageSelection) {
    for candidate in candidates {
        candidate.test_selection = coverage.normal.as_ref().map_or_else(
            || selected_tests(candidate, coverage.per_test.as_ref()),
            |normal| normal_coverage_selection(candidate, normal, coverage.per_test.as_ref()),
        );
    }
}

fn normal_coverage_selection(
    candidate: &MutationCandidate,
    normal: &CoverageMap,
    per_test: Option<&PerTestCoverageMap>,
) -> CandidateTestSelection {
    if normal.covers(&candidate.source, candidate.evidence.line) {
        selected_tests(candidate, per_test)
    } else {
        CandidateTestSelection::NotCovered
    }
}

fn selected_tests(
    candidate: &MutationCandidate,
    per_test: Option<&PerTestCoverageMap>,
) -> CandidateTestSelection {
    per_test
        .and_then(|coverage| coverage.tests_for(&candidate.source, candidate.evidence.line))
        .filter(|tests| !tests.is_empty())
        .map_or(
            CandidateTestSelection::FullSuite,
            CandidateTestSelection::Tests,
        )
}

fn collect_coverage(
    workspaces: &[Arc<Workspace>],
    timeout: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
) -> Result<CoverageSelection, RunError> {
    if !controls.coverage.enabled && !controls.coverage.per_test {
        return Ok(CoverageSelection::default());
    }
    if !execution.uses_cargo() {
        return Err(run_error("LLVM coverage requires the Cargo test command"));
    }
    let mut selection = CoverageSelection::default();
    if controls.coverage.enabled {
        selection.normal = Some(collect_normal_coverage(workspaces, timeout, execution)?);
    }
    if controls.coverage.per_test {
        selection.per_test = Some(collect_per_test_coverage(workspaces, timeout, execution)?);
    }
    Ok(selection)
}

fn collect_normal_coverage(
    workspaces: &[Arc<Workspace>],
    timeout: Duration,
    execution: &TestExecution,
) -> Result<CoverageMap, RunError> {
    let mut coverage = CoverageMap::default();
    for workspace in coverage_workspaces(workspaces, execution.recursive) {
        stop_if_interrupted()?;
        coverage.add(collect_llvm_profile(workspace, timeout, execution, None)?);
    }
    Ok(coverage)
}

fn collect_per_test_coverage(
    workspaces: &[Arc<Workspace>],
    timeout: Duration,
    execution: &TestExecution,
) -> Result<PerTestCoverageMap, RunError> {
    let mut coverage = PerTestCoverageMap::default();
    for workspace in coverage_workspaces(workspaces, execution.recursive) {
        let tests = list_cargo_tests(workspace, timeout, execution)?;
        if tests.is_empty() {
            continue;
        }
        let temporary = TemporaryWorkspace::create()?;
        let result = (|| {
            let copied_workspace = copy_workspace(workspace, temporary.path())?;
            let copied_manifest = copied_path(workspace, temporary.path(), &workspace.manifest)?;
            let profile_path = temporary.path().join("coverage.lcov");
            for test in &tests {
                stop_if_interrupted()?;
                run_llvm_cov_command(
                    &copied_workspace,
                    &copied_manifest,
                    temporary.path(),
                    &profile_path,
                    timeout,
                    execution,
                    Some(test),
                )?;
                let profile = read_restored_profile(
                    &profile_path,
                    &copied_workspace,
                    temporary.path(),
                    &workspace.layout_root,
                )?;
                coverage.add(profile, test);
            }
            Ok(())
        })();
        temporary.finish(result, false)?;
    }
    Ok(coverage)
}

fn coverage_workspaces(workspaces: &[Arc<Workspace>], recursive: bool) -> Vec<&Workspace> {
    let mut scopes = BTreeSet::new();
    workspaces
        .iter()
        .filter(|workspace| {
            let scope = if recursive {
                &workspace.root
            } else {
                &workspace.manifest
            };
            scopes.insert(scope.clone())
        })
        .map(Arc::as_ref)
        .collect()
}

fn collect_llvm_profile(
    workspace: &Workspace,
    timeout: Duration,
    execution: &TestExecution,
    test: Option<&TestIdentity>,
) -> Result<crate::coverage::CoverageProfile, RunError> {
    let temporary = TemporaryWorkspace::create()?;
    let result = (|| {
        let copied_workspace = copy_workspace(workspace, temporary.path())?;
        let copied_manifest = copied_path(workspace, temporary.path(), &workspace.manifest)?;
        let profile = temporary.path().join("coverage.lcov");
        run_llvm_cov_command(
            &copied_workspace,
            &copied_manifest,
            temporary.path(),
            &profile,
            timeout,
            execution,
            test,
        )?;
        read_restored_profile(
            &profile,
            &copied_workspace,
            temporary.path(),
            &workspace.layout_root,
        )
    })();
    temporary.finish(result, false)
}

fn read_restored_profile(
    profile_path: &Path,
    copied_workspace: &Path,
    temporary: &Path,
    layout_root: &Path,
) -> Result<crate::coverage::CoverageProfile, RunError> {
    parse_lcov(profile_path, copied_workspace)
        .and_then(|profile| profile.restore_workspace_paths(temporary, layout_root))
        .map_err(run_error)
}

fn run_llvm_cov_command(
    workspace_root: &Path,
    manifest: &Path,
    temporary: &Path,
    profile: &Path,
    timeout: Duration,
    execution: &TestExecution,
    test: Option<&TestIdentity>,
) -> Result<(), RunError> {
    let diagnostics = coverage_diagnostic_file(temporary)?;
    let diagnostic_stdout = diagnostics.try_clone().map_err(|error| {
        run_error(format!(
            "could not prepare LLVM coverage diagnostics: {error}"
        ))
    })?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command.arg("llvm-cov");
    if test.is_some() {
        command.arg("test");
    }
    command
        .args(["--manifest-path"])
        .arg(manifest)
        .args(["--lcov", "--output-path"])
        .arg(profile)
        .current_dir(workspace_root)
        .env_remove("CARGO_TARGET_DIR")
        .env(
            "CARGO_LLVM_COV_TARGET_DIR",
            temporary.join("llvm-cov-target"),
        )
        .env("CARGO_LLVM_COV_BUILD_DIR", temporary.join("llvm-cov-build"))
        .stdout(Stdio::from(diagnostic_stdout))
        .stderr(Stdio::from(diagnostics));
    if execution.recursive && test.is_none() {
        command.arg("--workspace");
    }
    if let Some(test) = test {
        append_test_target(&mut command, test);
        command.args(&execution.cargo_flags);
        command.args(["--", "--exact", &test.name]);
    } else {
        command.args(&execution.cargo_flags);
    }
    stop_if_interrupted()?;
    configure_process_group(&mut command);
    let mut child = ProcessChild::new(command.spawn().map_err(|error| {
        run_error(format!(
            "could not run cargo llvm-cov: {error}; install cargo-llvm-cov to use coverage"
        ))
    })?);
    match wait_for_process(&mut child, timeout)? {
        ProcessOutcome::Exited(status) if status.success() => Ok(()),
        ProcessOutcome::Exited(_) => Err(llvm_coverage_command_error(temporary)),
        ProcessOutcome::TimedOut => Err(run_error(format!(
            "LLVM coverage command timed out after {} seconds",
            timeout.as_secs()
        ))),
    }
}

fn coverage_diagnostic_file(temporary: &Path) -> Result<fs::File, RunError> {
    let path = temporary.join("llvm-cov-stderr");
    fs::File::create(&path).map_err(|error| {
        run_error(format!(
            "could not create LLVM coverage diagnostics: {error}"
        ))
    })
}

fn llvm_coverage_command_error(temporary: &Path) -> RunError {
    let detail = fs::read_to_string(temporary.join("llvm-cov-stderr")).unwrap_or_default();
    run_error(format!(
        "could not collect LLVM coverage: {}; install cargo-llvm-cov and llvm-tools-preview",
        cargo_detail(detail)
    ))
}

fn list_cargo_tests(
    workspace: &Workspace,
    timeout: Duration,
    execution: &TestExecution,
) -> Result<Vec<TestIdentity>, RunError> {
    let temporary = TemporaryWorkspace::create()?;
    let result = (|| {
        let copied_workspace = copy_workspace(workspace, temporary.path())?;
        let copied_manifest = copied_path(workspace, temporary.path(), &workspace.manifest)?;
        let mut tests = BTreeSet::new();
        for test in cargo_test_targets(workspace, execution.recursive)? {
            stop_if_interrupted()?;
            tests.extend(list_cargo_test_target(
                &copied_workspace,
                &copied_manifest,
                temporary.path(),
                timeout,
                execution,
                &test,
            )?);
        }
        Ok(tests.into_iter().collect())
    })();
    temporary.finish(result, false)
}

fn list_cargo_test_target(
    workspace_root: &Path,
    manifest: &Path,
    temporary: &Path,
    timeout: Duration,
    execution: &TestExecution,
    target: &TestIdentity,
) -> Result<Vec<TestIdentity>, RunError> {
    let output = temporary.join("test-list");
    let diagnostics = coverage_diagnostic_file(temporary)?;
    let output_file = fs::File::create(&output)
        .map_err(|error| run_error(format!("could not create Cargo test list: {error}")))?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .args(["test", "--manifest-path"])
        .arg(manifest)
        .args(["--target-dir"])
        .arg(temporary.join("test-list-target"))
        .current_dir(workspace_root)
        .env_remove("CARGO_TARGET_DIR")
        .stdout(Stdio::from(output_file))
        .stderr(Stdio::from(diagnostics));
    append_test_target(&mut command, target);
    command.args(&execution.cargo_flags);
    command.args(["--", "--list"]);
    stop_if_interrupted()?;
    configure_process_group(&mut command);
    let mut child = ProcessChild::new(command.spawn().map_err(|error| {
        run_error(format!(
            "could not run cargo test for per-test coverage: {error}"
        ))
    })?);
    match wait_for_process(&mut child, timeout)? {
        ProcessOutcome::Exited(status) if status.success() => {
            parse_cargo_test_list(&output, target)
        }
        ProcessOutcome::Exited(_) => Err(llvm_coverage_command_error(temporary)),
        ProcessOutcome::TimedOut => Err(run_error(format!(
            "Cargo test listing timed out after {} seconds",
            timeout.as_secs()
        ))),
    }
}

fn parse_cargo_test_list(
    path: &Path,
    target: &TestIdentity,
) -> Result<Vec<TestIdentity>, RunError> {
    let output = fs::read_to_string(path)
        .map_err(|error| run_error(format!("could not read Cargo test list: {error}")))?;
    let mut tests = BTreeSet::new();
    for line in output.lines() {
        if let Some(name) = line.strip_suffix(": test") {
            if name.is_empty() {
                return Err(run_error("Cargo test list has an empty test name"));
            }
            tests.insert(TestIdentity {
                package: target.package.clone(),
                target: target.target.clone(),
                name: name.to_owned(),
            });
        }
    }
    Ok(tests.into_iter().collect())
}

fn cargo_test_targets(
    workspace: &Workspace,
    recursive: bool,
) -> Result<Vec<TestIdentity>, RunError> {
    let metadata = metadata_for_directory(&workspace.root, &workspace.manifest)?;
    let packages = if recursive {
        metadata.workspace_packages()
    } else {
        metadata
            .packages
            .iter()
            .filter(|package| package.manifest_path.as_std_path() == workspace.manifest)
            .collect()
    };
    let mut targets = BTreeSet::new();
    for package in packages {
        for target in &package.targets {
            if let Some(target) = cargo_test_target(target) {
                targets.insert(TestIdentity {
                    package: package.name.to_string(),
                    target,
                    name: String::new(),
                });
            }
        }
    }
    Ok(targets.into_iter().collect())
}

fn cargo_test_target(target: &Target) -> Option<TestTarget> {
    if !target.test || !target.required_features.is_empty() {
        return None;
    }
    if target.kind.contains(&TargetKind::Test) {
        Some(TestTarget::Integration(target.name.clone()))
    } else if target.kind.contains(&TargetKind::Lib) || target.kind.contains(&TargetKind::ProcMacro)
    {
        Some(TestTarget::Library)
    } else if target.kind.contains(&TargetKind::Bin) {
        Some(TestTarget::Binary(target.name.clone()))
    } else if target.kind.contains(&TargetKind::Example) {
        Some(TestTarget::Example(target.name.clone()))
    } else if target.kind.contains(&TargetKind::Bench) {
        Some(TestTarget::Benchmark(target.name.clone()))
    } else {
        None
    }
}

fn append_test_target(command: &mut Command, test: &TestIdentity) {
    command.args(["--package", &test.package]);
    match &test.target {
        TestTarget::Library => {
            command.arg("--lib");
        }
        TestTarget::Binary(name) => {
            command.args(["--bin", name]);
        }
        TestTarget::Example(name) => {
            command.args(["--example", name]);
        }
        TestTarget::Integration(name) => {
            command.args(["--test", name]);
        }
        TestTarget::Benchmark(name) => {
            command.args(["--bench", name]);
        }
    }
}

fn test_candidates(
    candidates: Vec<MutationCandidate>,
    timeout: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
    counters: &Arc<ProgressCounters>,
    warm: &WarmBuilds,
) -> Result<Vec<MutationResult>, RunError> {
    let workers = active_worker_count(candidates.len(), execution, controls);
    log_worker_count(execution, workers);
    // Cap each Cargo build so worker count times Cargo jobs stays near the CPU count.
    let mut execution = execution.clone();
    execution.build_jobs = NonZeroUsize::new(cargo_build_jobs(workers));
    if workers < 2 {
        return test_candidates_sequential(
            candidates, timeout, &execution, controls, counters, warm,
        );
    }
    // Parallel workers each need a private writable copy of the clean suite build.
    warm.seed_each_worker()?;
    test_candidates_in_parallel(
        candidates, workers, timeout, &execution, controls, counters, warm,
    )
}

fn active_worker_count(
    candidate_count: usize,
    execution: &TestExecution,
    controls: &ExecutionControls,
) -> usize {
    if execution.uses_cargo() {
        controls.workers.get().min(candidate_count)
    } else {
        1
    }
}

/// Returns Cargo `-j` jobs for each mutation worker.
///
/// The product of worker count and this value stays near the host CPU count.
fn cargo_build_jobs(worker_count: usize) -> usize {
    let cpus = thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(1);
    (cpus / worker_count.max(1)).max(1)
}

fn test_candidates_sequential(
    candidates: Vec<MutationCandidate>,
    timeout: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
    counters: &ProgressCounters,
    warm: &WarmBuilds,
) -> Result<Vec<MutationResult>, RunError> {
    let mut results = Vec::with_capacity(candidates.len());
    let mut scratch = None;
    for candidate in candidates {
        if mutation_run_was_interrupted() {
            return Err(run_error("mutation run interrupted"));
        }
        results.push(test_candidate(
            candidate,
            timeout,
            execution,
            controls,
            counters,
            &mut scratch,
            warm,
        ));
        if mutation_run_was_interrupted() {
            return Err(run_error("mutation run interrupted"));
        }
    }
    Ok(results)
}

fn test_candidates_in_parallel(
    candidates: Vec<MutationCandidate>,
    workers: usize,
    timeout: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
    counters: &Arc<ProgressCounters>,
    warm: &WarmBuilds,
) -> Result<Vec<MutationResult>, RunError> {
    let candidates = Arc::new(Mutex::new(indexed_candidates(candidates)));
    let indexed_results = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let candidates = Arc::clone(&candidates);
            let execution = execution.clone();
            let controls = controls.clone();
            let counters = Arc::clone(counters);
            handles.push(scope.spawn(move || {
                test_mutation_worker(candidates, timeout, execution, controls, &counters, warm)
            }));
        }
        collect_worker_results(handles)
    })?;
    if mutation_run_was_interrupted() {
        return Err(run_error("mutation run interrupted"));
    }
    Ok(results_in_plan_order(indexed_results))
}

fn indexed_candidates(candidates: Vec<MutationCandidate>) -> VecDeque<IndexedCandidate> {
    candidates
        .into_iter()
        .enumerate()
        .map(|(index, candidate)| IndexedCandidate { index, candidate })
        .collect()
}

fn test_mutation_worker(
    candidates: Arc<Mutex<VecDeque<IndexedCandidate>>>,
    timeout: Duration,
    execution: TestExecution,
    controls: ExecutionControls,
    counters: &ProgressCounters,
    warm: &WarmBuilds,
) -> Result<Vec<IndexedResult>, RunError> {
    let mut results = Vec::new();
    let mut scratch = None;
    while let Some(candidate) = next_candidate(&candidates)? {
        if mutation_run_was_interrupted() {
            break;
        }
        let result = test_candidate(
            candidate.candidate,
            timeout,
            &execution,
            &controls,
            counters,
            &mut scratch,
            warm,
        );
        results.push(IndexedResult {
            index: candidate.index,
            result,
        });
        if mutation_run_was_interrupted() {
            break;
        }
    }
    Ok(results)
}

fn next_candidate(
    candidates: &Mutex<VecDeque<IndexedCandidate>>,
) -> Result<Option<IndexedCandidate>, RunError> {
    candidates
        .lock()
        .map_err(|_| run_error("mutation worker queue stopped after a previous panic"))
        .map(|mut candidates| candidates.pop_front())
}

fn collect_worker_results(
    handles: Vec<thread::ScopedJoinHandle<'_, Result<Vec<IndexedResult>, RunError>>>,
) -> Result<Vec<IndexedResult>, RunError> {
    let mut results = Vec::new();
    let mut first_error = None;
    for handle in handles {
        match handle.join() {
            Ok(Ok(worker_results)) => results.extend(worker_results),
            Ok(Err(error)) => record_worker_error(&mut first_error, error),
            Err(_) => record_worker_error(
                &mut first_error,
                run_error("mutation worker stopped unexpectedly"),
            ),
        }
    }
    first_error.map_or(Ok(results), Err)
}

fn record_worker_error(first_error: &mut Option<RunError>, error: RunError) {
    if first_error.is_none() {
        *first_error = Some(error);
    }
}

fn results_in_plan_order(mut results: Vec<IndexedResult>) -> Vec<MutationResult> {
    results.sort_by_key(|result| result.index);
    results.into_iter().map(|result| result.result).collect()
}

enum SchemataRunOutcome {
    Done(Vec<MutationResult>),
    Fallback(MutationPlan),
}

struct SchemataFlags {
    build_flags: Vec<String>,
    libtest_args: Vec<String>,
    skips_doctests: bool,
    uses_manifest_dir: bool,
}

struct CompiledSchemata {
    temporary: TemporaryWorkspace,
    workspace: Arc<Workspace>,
    copied_workspace: PathBuf,
    package_directory: PathBuf,
    executables: Vec<CompiledTestExecutable>,
    originals: BTreeMap<PathBuf, String>,
    included_ids: BTreeSet<u32>,
    snapshot: WorkspaceSnapshot,
    uses_manifest_dir: bool,
}

struct SchemataCleanTiming {
    test_only: Duration,
    build_and_test: Duration,
}

fn try_run_with_schemata(
    plan: MutationPlan,
    timeout: Duration,
    early_budget: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
    counters: &Arc<ProgressCounters>,
) -> Result<SchemataRunOutcome, RunError> {
    let Some(flags) = schemata_eligible_flags(&plan, execution, controls) else {
        return Ok(SchemataRunOutcome::Fallback(plan));
    };
    let Some((mut compiled, timing)) =
        build_and_verify_schemata(&plan.candidates, &flags, early_budget, execution)?
    else {
        return Ok(SchemataRunOutcome::Fallback(plan));
    };
    let mutant_timeout = adaptive_timeout(timeout, controls.timeout_coefficient, timing.test_only);
    let fallback_timeout =
        adaptive_timeout(timeout, controls.timeout_coefficient, timing.build_and_test);
    let run_context = SchemataRunContext {
        flags: &flags,
        timeout: mutant_timeout,
        fallback_timeout,
        execution,
        controls,
        counters,
    };
    let results = finish_schemata_run(plan, &mut compiled, &run_context)?;
    Ok(SchemataRunOutcome::Done(results))
}

fn schemata_eligible_flags(
    plan: &MutationPlan,
    execution: &TestExecution,
    controls: &ExecutionControls,
) -> Option<SchemataFlags> {
    if !schemata_controls_allow(execution, controls) || !has_enough_covered_candidates(plan) {
        return None;
    }
    let mut flags = parse_schemata_flags(&execution.cargo_flags)?;
    let first = &plan.candidates[0].workspace;
    if !all_workspaces_in_scope(plan, first, execution.recursive) {
        return None;
    }
    flags.uses_manifest_dir = schemata_workspace_uses_manifest_dir(first, flags.skips_doctests)?;
    Some(flags)
}

fn schemata_controls_allow(execution: &TestExecution, controls: &ExecutionControls) -> bool {
    execution.uses_cargo()
        && !controls.no_exec
        && !controls.keep_temporary
        && !rustflags_denies_lints()
}

fn has_enough_covered_candidates(plan: &MutationPlan) -> bool {
    plan.candidates
        .iter()
        .filter(|candidate| candidate.test_selection != CandidateTestSelection::NotCovered)
        .count()
        >= 2
}

fn schemata_workspace_uses_manifest_dir(
    workspace: &Workspace,
    skips_doctests: bool,
) -> Option<bool> {
    if has_configured_cargo_runner(&workspace.root) {
        return None;
    }
    let scan = inspect_schemata_workspace(&workspace.root, &workspace.excluded_copy_roots);
    if (!skips_doctests && scan.has_doctests) || scan.has_deny_lints || scan.has_env_clear {
        return None;
    }
    Some(scan.uses_manifest_dir)
}

fn all_workspaces_in_scope(plan: &MutationPlan, first: &Workspace, recursive: bool) -> bool {
    let matches_scope = |workspace: &Workspace| {
        if recursive {
            workspace.root == first.root
        } else {
            workspace.manifest == first.manifest
        }
    };
    plan.workspaces.iter().all(|ws| matches_scope(ws))
        && plan.candidates.iter().all(|c| matches_scope(&c.workspace))
}

fn rustflags_denies_lints() -> bool {
    let raw = env::var("RUSTFLAGS").unwrap_or_default();
    let encoded = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    raw.split_whitespace()
        .chain(encoded.split('\x1f'))
        .any(|token| {
            matches!(token, "-D" | "--deny" | "-F" | "--forbid")
                || token.starts_with("-D")
                || token.starts_with("-F")
                || token.starts_with("--deny=")
                || token.starts_with("--forbid=")
        })
}

fn has_configured_cargo_runner(workspace_root: &Path) -> bool {
    if env::vars_os().any(|(key, value)| {
        let key = key.to_string_lossy();
        key.starts_with("CARGO_TARGET_") && key.ends_with("_RUNNER") && !value.is_empty()
    }) {
        return true;
    }
    for ancestor in workspace_root.ancestors() {
        if cargo_config_sets_runner(&ancestor.join(".cargo")) {
            return true;
        }
    }
    let cargo_home = env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| {
        env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(|home| PathBuf::from(home).join(".cargo"))
    });
    cargo_home.is_some_and(|home| cargo_config_sets_runner(&home))
}

fn cargo_config_sets_runner(directory: &Path) -> bool {
    for name in ["config.toml", "config"] {
        let path = directory.join(name);
        if let Ok(text) = fs::read_to_string(&path) {
            if text.contains("runner") || text.contains("include") {
                return true;
            }
        }
    }
    false
}

fn parse_schemata_flags(cargo_flags: &[String]) -> Option<SchemataFlags> {
    let split = cargo_flags.iter().position(|flag| flag == "--");
    let before = match split {
        Some(index) => &cargo_flags[..index],
        None => cargo_flags,
    };
    let mut build_flags = Vec::new();
    let mut libtest_args = Vec::new();
    let mut iter = before.iter();
    while let Some(flag) = iter.next() {
        if !flag.starts_with('-') {
            libtest_args.push(flag.clone());
            continue;
        }
        if is_schemata_value_flag(flag) {
            let value = iter.next()?;
            build_flags.push(flag.clone());
            build_flags.push(value.clone());
            continue;
        }
        if is_allowed_schemata_flag(flag) {
            build_flags.push(flag.clone());
            continue;
        }
        return None;
    }
    if let Some(split_index) = split {
        libtest_args.extend(cargo_flags[split_index + 1..].iter().cloned());
    }
    let skips_doctests = build_flags.iter().any(|flag| flag_skips_doctests(flag));
    Some(SchemataFlags {
        build_flags,
        libtest_args,
        skips_doctests,
        uses_manifest_dir: false,
    })
}

fn is_schemata_value_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--bin"
            | "--test"
            | "--example"
            | "--bench"
            | "--package"
            | "-p"
            | "--features"
            | "-F"
            | "--profile"
            | "--jobs"
            | "-j"
    )
}

fn is_allowed_schemata_flag(flag: &str) -> bool {
    const EXACT: &[&str] = &[
        "--lib",
        "--bins",
        "--tests",
        "--examples",
        "--benches",
        "--all-targets",
        "--workspace",
        "--all-features",
        "--no-default-features",
        "--release",
        "--offline",
        "--frozen",
        "--locked",
        "--no-fail-fast",
    ];
    const PREFIXES: &[&str] = &[
        "--bin=",
        "--test=",
        "--example=",
        "--bench=",
        "--package=",
        "--features=",
        "--profile=",
        "--jobs=",
    ];
    EXACT.contains(&flag) || PREFIXES.iter().any(|prefix| flag.starts_with(prefix))
}

fn flag_skips_doctests(flag: &str) -> bool {
    const EXACT: &[&str] = &[
        "--lib",
        "--bins",
        "--bin",
        "--tests",
        "--test",
        "--examples",
        "--example",
        "--benches",
        "--bench",
    ];
    const PREFIXES: &[&str] = &["--bin=", "--test=", "--example=", "--bench="];
    EXACT.contains(&flag) || PREFIXES.iter().any(|prefix| flag.starts_with(prefix))
}

fn apply_fast_test_profile(command: &mut Command) {
    let cpus = thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(1);
    let cgu = if cpus <= 1 { 1 } else { cpus.min(4) };
    command
        .env("CARGO_PROFILE_TEST_CODEGEN_UNITS", cgu.to_string())
        .env("CARGO_PROFILE_TEST_DEBUG", "0")
        .env("CARGO_INCREMENTAL", "0");
}

fn build_and_verify_schemata(
    candidates: &[MutationCandidate],
    flags: &SchemataFlags,
    early_budget: Duration,
    execution: &TestExecution,
) -> Result<Option<(CompiledSchemata, SchemataCleanTiming)>, RunError> {
    let build_started = Instant::now();
    let Some(mut compiled) =
        compile_schemata_with_pruning(candidates, flags, early_budget, execution)?
    else {
        return Ok(None);
    };
    let test_started = Instant::now();
    let target = SchemataExecTarget {
        executables: &compiled.executables,
        compiled_root: compiled.temporary.path(),
        worker_root: compiled.temporary.path(),
        fallback_package_dir: &compiled.package_directory,
        libtest_args: &flags.libtest_args,
    };
    let proof = run_schemata_executables(
        &target,
        None,
        &CandidateTestSelection::FullSuite,
        early_budget,
    )?;
    let test_only = test_started.elapsed();
    let build_and_test = build_started.elapsed();
    let clean_dirtied = compiled.snapshot.restore(None).map_err(run_error)?;
    if clean_dirtied {
        compiled.uses_manifest_dir = true;
    }
    match proof {
        SchemataExecOutcome::Escaped => Ok(Some((
            compiled,
            SchemataCleanTiming {
                test_only,
                build_and_test,
            },
        ))),
        SchemataExecOutcome::Killed
        | SchemataExecOutcome::TimedOut
        | SchemataExecOutcome::Unsupported => Ok(None),
    }
}

fn compile_schemata_with_pruning(
    candidates: &[MutationCandidate],
    flags: &SchemataFlags,
    timeout: Duration,
    execution: &TestExecution,
) -> Result<Option<CompiledSchemata>, RunError> {
    let workspace = candidates[0].workspace.clone();
    let temporary = TemporaryWorkspace::create()?;
    let copied_workspace = copy_workspace(&workspace, temporary.path())?;
    let package_directory = copied_package_directory(&workspace, temporary.path())?;
    let edits_by_source = collect_schemata_edits(candidates);
    let originals = read_schemata_originals(&edits_by_source)?;
    let mut excluded_ids = BTreeSet::new();
    let mut rewritten_map = rewrite_all_schemata_files(
        &workspace,
        temporary.path(),
        &edits_by_source,
        &originals,
        &mut excluded_ids,
    )?;
    for _ in 0..4 {
        let included_ids = collect_included_ids(&rewritten_map);
        if included_ids.is_empty() {
            return Ok(None);
        }
        let outcome = run_schemata_cargo_build(
            temporary.path(),
            &copied_workspace,
            &workspace,
            flags,
            timeout,
            execution,
        )?;
        match outcome {
            SchemataBuildOutcome::Compiled(executables) => {
                if executables.is_empty() {
                    return Ok(None);
                }
                let snapshot = capture_scratch_snapshot(temporary.path())?;
                return Ok(Some(CompiledSchemata {
                    temporary,
                    workspace,
                    copied_workspace,
                    package_directory,
                    executables,
                    originals,
                    included_ids,
                    snapshot,
                    uses_manifest_dir: flags.uses_manifest_dir,
                }));
            }
            SchemataBuildOutcome::Failed(error_spans) => {
                let pruned = prune_from_errors(&rewritten_map, &copied_workspace, &error_spans);
                let added = apply_prune_exclusions(&pruned, &rewritten_map, &mut excluded_ids);
                if !added {
                    return Ok(None);
                }
                rewritten_map = rewrite_all_schemata_files(
                    &workspace,
                    temporary.path(),
                    &edits_by_source,
                    &originals,
                    &mut excluded_ids,
                )?;
            }
            SchemataBuildOutcome::TimedOut => return Ok(None),
        }
    }
    Ok(None)
}

fn copied_package_directory(workspace: &Workspace, temporary: &Path) -> Result<PathBuf, RunError> {
    let manifest = copied_path(workspace, temporary, &workspace.manifest)?;
    manifest
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| run_error("manifest has no parent directory"))
}

fn collect_schemata_edits(candidates: &[MutationCandidate]) -> BTreeMap<PathBuf, Vec<SourceEdit>> {
    let mut grouped = BTreeMap::<PathBuf, Vec<SourceEdit>>::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if candidate.test_selection == CandidateTestSelection::NotCovered {
            continue;
        }
        let (range, replacement) = candidate.mutation.identity();
        grouped
            .entry(candidate.source.clone())
            .or_default()
            .push(SourceEdit {
                id: index as u32,
                range,
                replacement: replacement.to_owned(),
            });
    }
    grouped
}

fn read_schemata_originals(
    edits_by_source: &BTreeMap<PathBuf, Vec<SourceEdit>>,
) -> Result<BTreeMap<PathBuf, String>, RunError> {
    let mut originals = BTreeMap::new();
    for path in edits_by_source.keys() {
        let text = fs::read_to_string(path)
            .map_err(|error| run_error(format!("could not read {}: {error}", path.display())))?;
        originals.insert(path.clone(), text);
    }
    Ok(originals)
}

fn rewrite_all_schemata_files(
    workspace: &Workspace,
    temporary: &Path,
    edits_by_source: &BTreeMap<PathBuf, Vec<SourceEdit>>,
    originals: &BTreeMap<PathBuf, String>,
    excluded_ids: &mut BTreeSet<u32>,
) -> Result<BTreeMap<PathBuf, RewrittenSource>, RunError> {
    let mut rewritten_map = BTreeMap::new();
    for (path, edits) in edits_by_source {
        let original = &originals[path];
        let active: Vec<SourceEdit> = edits
            .iter()
            .filter(|edit| !excluded_ids.contains(&edit.id))
            .map(|edit| SourceEdit {
                id: edit.id,
                range: edit.range.clone(),
                replacement: edit.replacement.clone(),
            })
            .collect();
        let copied = copied_path(workspace, temporary, path)?;
        if active.is_empty() {
            write_scratch_file(temporary, &copied, original.as_bytes()).map_err(|error| {
                run_error(format!("could not restore {}: {error}", copied.display()))
            })?;
            continue;
        }
        let rewritten = rewrite_source(original, &active);
        excluded_ids.extend(rewritten.excluded.iter().copied());
        let contents = if rewritten.included.is_empty() {
            original.as_bytes()
        } else {
            rewritten.text.as_bytes()
        };
        write_scratch_file(temporary, &copied, contents)
            .map_err(|error| run_error(format!("could not write {}: {error}", copied.display())))?;
        if !rewritten.included.is_empty() {
            rewritten_map.insert(copied, rewritten);
        }
    }
    Ok(rewritten_map)
}

fn collect_included_ids(rewritten_map: &BTreeMap<PathBuf, RewrittenSource>) -> BTreeSet<u32> {
    let mut ids = BTreeSet::new();
    for rewritten in rewritten_map.values() {
        ids.extend(rewritten.included.iter().copied());
    }
    ids
}

fn apply_prune_exclusions(
    pruned: &crate::schemata::PruneResult,
    rewritten_map: &BTreeMap<PathBuf, RewrittenSource>,
    excluded_ids: &mut BTreeSet<u32>,
) -> bool {
    let before = excluded_ids.len();
    excluded_ids.extend(pruned.pruned_ids.iter().copied());
    for file in &pruned.unmapped_files {
        if let Some(rewritten) = rewritten_map.get(file) {
            excluded_ids.extend(rewritten.included.iter().copied());
        }
    }
    excluded_ids.len() > before
}

enum SchemataBuildOutcome {
    Compiled(Vec<CompiledTestExecutable>),
    Failed(Vec<crate::schemata::CompilerErrorSpan>),
    TimedOut,
}

fn run_schemata_cargo_build(
    temporary: &Path,
    copied_workspace: &Path,
    workspace: &Workspace,
    flags: &SchemataFlags,
    timeout: Duration,
    execution: &TestExecution,
) -> Result<SchemataBuildOutcome, RunError> {
    let manifest = copied_path(workspace, temporary, &workspace.manifest)?;
    let messages_path = temporary.join("cargo-messages");
    let stderr_path = temporary.join("cargo-stderr");
    let messages_file = create_scratch_file(temporary, &messages_path).map_err(|error| {
        run_error(format!(
            "could not create Cargo message file {}: {error}",
            messages_path.display()
        ))
    })?;
    let stderr_file = create_scratch_file(temporary, &stderr_path).map_err(|error| {
        run_error(format!(
            "could not create Cargo diagnostic file {}: {error}",
            stderr_path.display()
        ))
    })?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .args([
            "test",
            "--no-run",
            "--message-format=json",
            "--manifest-path",
        ])
        .arg(manifest)
        .args(["--target-dir"])
        .arg(temporary.join("target"))
        .current_dir(copied_workspace)
        .env_remove("CARGO_TARGET_DIR")
        .stdout(Stdio::from(messages_file))
        .stderr(Stdio::from(stderr_file));
    apply_fast_test_profile(&mut command);
    if let Some(cargo_home) = &workspace.cargo_home {
        command.env("CARGO_HOME", copied_path(workspace, temporary, cargo_home)?);
    }
    if execution.recursive {
        command.arg("--workspace");
    }
    command.args(&flags.build_flags);
    stop_if_interrupted()?;
    configure_process_group(&mut command);
    let mut child = ProcessChild::new(
        command
            .spawn()
            .map_err(|error| run_error(format!("could not run cargo test: {error}")))?,
    );
    match wait_for_process(&mut child, timeout)? {
        ProcessOutcome::TimedOut => Ok(SchemataBuildOutcome::TimedOut),
        ProcessOutcome::Exited(status) => {
            let text = fs::read_to_string(&messages_path).unwrap_or_default();
            let parsed = parse_cargo_json_messages(&text);
            if status.success() {
                Ok(SchemataBuildOutcome::Compiled(parsed.executables))
            } else {
                Ok(SchemataBuildOutcome::Failed(parsed.error_spans))
            }
        }
    }
}

enum SchemataExecOutcome {
    Escaped,
    Killed,
    TimedOut,
    Unsupported,
}

struct SchemataExecTarget<'a> {
    executables: &'a [CompiledTestExecutable],
    compiled_root: &'a Path,
    worker_root: &'a Path,
    fallback_package_dir: &'a Path,
    libtest_args: &'a [String],
}

fn run_schemata_executables(
    target: &SchemataExecTarget<'_>,
    mutant_id: Option<u32>,
    selection: &CandidateTestSelection,
    timeout: Duration,
) -> Result<SchemataExecOutcome, RunError> {
    let deadline = Instant::now().checked_add(timeout);
    match selection {
        CandidateTestSelection::NotCovered => Ok(SchemataExecOutcome::Escaped),
        CandidateTestSelection::FullSuite => {
            for executable in target.executables {
                let Some(remaining) = remaining_until(deadline, timeout) else {
                    return Ok(SchemataExecOutcome::TimedOut);
                };
                let work_dir = executable_working_dir(executable, target);
                let outcome = run_single_test_binary(
                    &executable.path,
                    &work_dir,
                    target.libtest_args,
                    None,
                    mutant_id,
                    remaining,
                )?;
                if !matches!(outcome, SchemataExecOutcome::Escaped) {
                    return Ok(outcome);
                }
            }
            Ok(SchemataExecOutcome::Escaped)
        }
        CandidateTestSelection::Tests(tests) => {
            for test in tests {
                let Some(remaining) = remaining_until(deadline, timeout) else {
                    return Ok(SchemataExecOutcome::TimedOut);
                };
                let Some(executable) = find_matching_executable(target.executables, test) else {
                    return Ok(SchemataExecOutcome::Unsupported);
                };
                let work_dir = executable_working_dir(executable, target);
                let outcome = run_single_test_binary(
                    &executable.path,
                    &work_dir,
                    target.libtest_args,
                    Some(&test.name),
                    mutant_id,
                    remaining,
                )?;
                if !matches!(outcome, SchemataExecOutcome::Escaped) {
                    return Ok(outcome);
                }
            }
            Ok(SchemataExecOutcome::Escaped)
        }
    }
}

fn remaining_until(deadline: Option<Instant>, fallback: Duration) -> Option<Duration> {
    match deadline {
        Some(limit) => limit.checked_duration_since(Instant::now()),
        None => Some(fallback),
    }
}

fn executable_working_dir(
    executable: &CompiledTestExecutable,
    target: &SchemataExecTarget<'_>,
) -> PathBuf {
    let Some(package_dir) = &executable.package_dir else {
        return target.fallback_package_dir.to_path_buf();
    };
    if target.worker_root == target.compiled_root {
        return package_dir.clone();
    }
    package_dir
        .strip_prefix(target.compiled_root)
        .map(|relative| target.worker_root.join(relative))
        .unwrap_or_else(|_| target.fallback_package_dir.to_path_buf())
}

fn find_matching_executable<'a>(
    executables: &'a [CompiledTestExecutable],
    test: &TestIdentity,
) -> Option<&'a CompiledTestExecutable> {
    executables.iter().find(|exec| {
        (exec.package_name.is_empty() || exec.package_name == test.package)
            && executable_matches_target(exec, &test.target)
    })
}

fn executable_matches_target(exec: &CompiledTestExecutable, target: &TestTarget) -> bool {
    let (expected_name, expected_kind) = match target {
        TestTarget::Library => {
            return exec
                .target_kinds
                .iter()
                .any(|kind| kind == "lib" || kind == "proc-macro");
        }
        TestTarget::Binary(name) => (name.as_str(), "bin"),
        TestTarget::Integration(name) => (name.as_str(), "test"),
        TestTarget::Example(name) => (name.as_str(), "example"),
        TestTarget::Benchmark(name) => (name.as_str(), "bench"),
    };
    exec.target_name == expected_name && exec.target_kinds.iter().any(|kind| kind == expected_kind)
}

fn run_single_test_binary(
    executable: &Path,
    package_directory: &Path,
    libtest_args: &[String],
    exact_test: Option<&str>,
    mutant_id: Option<u32>,
    timeout: Duration,
) -> Result<SchemataExecOutcome, RunError> {
    let mut command = Command::new(executable);
    command
        .current_dir(package_directory)
        .env("CARGO_MANIFEST_DIR", package_directory)
        .args(libtest_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(name) = exact_test {
        command.args(["--exact", name]);
    }
    match mutant_id {
        Some(id) => {
            command.env(ACTIVE_MUTANT_VARIABLE, id.to_string());
        }
        None => {
            command.env_remove(ACTIVE_MUTANT_VARIABLE);
        }
    }
    stop_if_interrupted()?;
    configure_process_group(&mut command);
    let mut child = ProcessChild::new(command.spawn().map_err(|error| {
        run_error(format!(
            "could not run compiled test binary {}: {error}",
            executable.display()
        ))
    })?);
    match wait_for_process(&mut child, timeout)? {
        ProcessOutcome::Exited(status) if status.success() => Ok(SchemataExecOutcome::Escaped),
        ProcessOutcome::Exited(_) => Ok(SchemataExecOutcome::Killed),
        ProcessOutcome::TimedOut => Ok(SchemataExecOutcome::TimedOut),
    }
}

struct SchemataRunContext<'a> {
    flags: &'a SchemataFlags,
    timeout: Duration,
    fallback_timeout: Duration,
    execution: &'a TestExecution,
    controls: &'a ExecutionControls,
    counters: &'a Arc<ProgressCounters>,
}

fn finish_schemata_run(
    plan: MutationPlan,
    compiled: &mut CompiledSchemata,
    run_context: &SchemataRunContext<'_>,
) -> Result<Vec<MutationResult>, RunError> {
    let workers = active_worker_count(
        plan.candidates.len(),
        run_context.execution,
        run_context.controls,
    );
    log_worker_count(run_context.execution, workers);
    let mut results = Vec::with_capacity(plan.candidates.len());
    let mut schemata_items = Vec::new();
    let mut fallback_items = Vec::new();
    for (index, candidate) in plan.candidates.into_iter().enumerate() {
        if candidate.test_selection == CandidateTestSelection::NotCovered {
            results.push(IndexedResult {
                index,
                result: finalize_candidate(
                    candidate,
                    MutationState::NotCovered,
                    None,
                    run_context.execution,
                    run_context.controls,
                    run_context.counters,
                ),
            });
        } else if compiled.included_ids.contains(&(index as u32)) {
            schemata_items.push(IndexedCandidate { index, candidate });
        } else {
            fallback_items.push(IndexedCandidate { index, candidate });
        }
    }
    let (schemata_results, extra_fallback) =
        run_schemata_batch(schemata_items, compiled, workers, run_context)?;
    results.extend(schemata_results);
    fallback_items.extend(extra_fallback);
    if !fallback_items.is_empty() {
        let fallback_results = run_schemata_fallbacks(fallback_items, compiled, run_context)?;
        results.extend(fallback_results);
    }
    Ok(results_in_plan_order(results))
}

fn run_schemata_batch(
    items: Vec<IndexedCandidate>,
    compiled: &mut CompiledSchemata,
    workers: usize,
    run_context: &SchemataRunContext<'_>,
) -> Result<(Vec<IndexedResult>, Vec<IndexedCandidate>), RunError> {
    if workers < 2 || items.len() < 2 || compiled.uses_manifest_dir {
        return run_schemata_sequential(items, compiled, run_context);
    }
    run_schemata_parallel(items, compiled, workers, run_context)
}

fn run_schemata_sequential(
    items: Vec<IndexedCandidate>,
    compiled: &mut CompiledSchemata,
    run_context: &SchemataRunContext<'_>,
) -> Result<(Vec<IndexedResult>, Vec<IndexedCandidate>), RunError> {
    let mut results = Vec::with_capacity(items.len());
    let mut fallbacks = Vec::new();
    for item in items {
        stop_if_interrupted()?;
        log_candidate_start(run_context.execution, &item.candidate);
        let target = SchemataExecTarget {
            executables: &compiled.executables,
            compiled_root: compiled.temporary.path(),
            worker_root: compiled.temporary.path(),
            fallback_package_dir: &compiled.package_directory,
            libtest_args: &run_context.flags.libtest_args,
        };
        let outcome = run_schemata_executables(
            &target,
            Some(item.index as u32),
            &item.candidate.test_selection,
            run_context.timeout,
        )?;
        compiled.snapshot.restore(None).map_err(run_error)?;
        match outcome {
            SchemataExecOutcome::Unsupported => fallbacks.push(item),
            outcome => {
                let (state, error) = schemata_outcome_state(outcome, run_context.timeout);
                results.push(IndexedResult {
                    index: item.index,
                    result: finalize_candidate_after_start(
                        item.candidate,
                        state,
                        error,
                        run_context.execution,
                        run_context.controls,
                        run_context.counters,
                    ),
                });
            }
        }
    }
    Ok((results, fallbacks))
}

struct ParallelSchemataContext<'a> {
    executables: &'a [CompiledTestExecutable],
    workspace: &'a Workspace,
    compiled_root: &'a Path,
    snapshot_template: &'a WorkspaceSnapshot,
    libtest_args: &'a [String],
    timeout: Duration,
    queue: Mutex<VecDeque<IndexedCandidate>>,
    completed: Mutex<Vec<(IndexedCandidate, SchemataExecOutcome)>>,
}

struct ParallelSchemataOutput {
    completed: Vec<(IndexedCandidate, SchemataExecOutcome)>,
    remaining: Vec<IndexedCandidate>,
    dirtied: bool,
}

fn run_schemata_parallel(
    items: Vec<IndexedCandidate>,
    compiled: &mut CompiledSchemata,
    workers: usize,
    run_context: &SchemataRunContext<'_>,
) -> Result<(Vec<IndexedResult>, Vec<IndexedCandidate>), RunError> {
    let output = execute_schemata_workers(
        items,
        compiled,
        &run_context.flags.libtest_args,
        workers,
        run_context.timeout,
    )?;
    if output.dirtied {
        compiled.snapshot.restore(None).map_err(run_error)?;
        let mut rerun: Vec<IndexedCandidate> = output
            .completed
            .into_iter()
            .map(|(item, _)| item)
            .chain(output.remaining)
            .collect();
        rerun.sort_by_key(|item| item.index);
        return run_schemata_sequential(rerun, compiled, run_context);
    }
    Ok(finalize_parallel_schemata_outcomes(
        output.completed,
        run_context,
    ))
}

fn execute_schemata_workers(
    items: Vec<IndexedCandidate>,
    compiled: &mut CompiledSchemata,
    libtest_args: &[String],
    workers: usize,
    timeout: Duration,
) -> Result<ParallelSchemataOutput, RunError> {
    let context = ParallelSchemataContext {
        executables: &compiled.executables,
        workspace: &compiled.workspace,
        compiled_root: compiled.temporary.path(),
        snapshot_template: &compiled.snapshot,
        libtest_args,
        timeout,
        queue: Mutex::new(VecDeque::from(items)),
        completed: Mutex::new(Vec::new()),
    };
    let worker_error: Result<(), RunError> = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| scope.spawn(|| run_schemata_worker_loop(&context)))
            .collect();
        join_unit_handles(handles)
    });
    let ParallelSchemataContext {
        queue, completed, ..
    } = context;
    worker_error?;
    stop_if_interrupted()?;
    let compiled_dirtied = compiled.snapshot.restore(None).map_err(run_error)?;
    let completed = completed
        .into_inner()
        .map_err(|_| run_error("schemata result lock poisoned"))?;
    let remaining = queue
        .into_inner()
        .map_err(|_| run_error("schemata worker queue poisoned"))?
        .into_iter()
        .collect();
    Ok(ParallelSchemataOutput {
        completed,
        remaining,
        dirtied: compiled_dirtied,
    })
}

fn run_schemata_worker_loop(context: &ParallelSchemataContext<'_>) -> Result<(), RunError> {
    let temporary = TemporaryWorkspace::create()?;
    let mut snapshot = context
        .snapshot_template
        .materialize_into(temporary.path())
        .map_err(run_error)?;
    let worker_package_dir = copied_package_directory(context.workspace, temporary.path())?;
    while !mutation_run_was_interrupted() {
        let next = context
            .queue
            .lock()
            .map_err(|_| run_error("schemata worker queue stopped"))?
            .pop_front();
        let Some(item) = next else {
            return Ok(());
        };
        let target = SchemataExecTarget {
            executables: context.executables,
            compiled_root: context.compiled_root,
            worker_root: temporary.path(),
            fallback_package_dir: &worker_package_dir,
            libtest_args: context.libtest_args,
        };
        let outcome = run_schemata_executables(
            &target,
            Some(item.index as u32),
            &item.candidate.test_selection,
            context.timeout,
        )?;
        snapshot.restore(None).map_err(run_error)?;
        context
            .completed
            .lock()
            .map_err(|_| run_error("schemata result lock poisoned"))?
            .push((item, outcome));
    }
    Ok(())
}

fn join_unit_handles(
    handles: Vec<thread::ScopedJoinHandle<'_, Result<(), RunError>>>,
) -> Result<(), RunError> {
    let mut first_error = None;
    for handle in handles {
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => record_worker_error(&mut first_error, error),
            Err(_) => record_worker_error(
                &mut first_error,
                run_error("schemata worker stopped unexpectedly"),
            ),
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn finalize_parallel_schemata_outcomes(
    completed: Vec<(IndexedCandidate, SchemataExecOutcome)>,
    run_context: &SchemataRunContext<'_>,
) -> (Vec<IndexedResult>, Vec<IndexedCandidate>) {
    let mut results = Vec::with_capacity(completed.len());
    let mut fallbacks = Vec::new();
    for (item, outcome) in completed {
        if matches!(outcome, SchemataExecOutcome::Unsupported) {
            fallbacks.push(item);
            continue;
        }
        log_candidate_start(run_context.execution, &item.candidate);
        let (state, error) = schemata_outcome_state(outcome, run_context.timeout);
        results.push(IndexedResult {
            index: item.index,
            result: finalize_candidate_after_start(
                item.candidate,
                state,
                error,
                run_context.execution,
                run_context.controls,
                run_context.counters,
            ),
        });
    }
    (results, fallbacks)
}

fn run_schemata_fallbacks(
    fallback_items: Vec<IndexedCandidate>,
    compiled: &mut CompiledSchemata,
    run_context: &SchemataRunContext<'_>,
) -> Result<Vec<IndexedResult>, RunError> {
    for (path, original) in &compiled.originals {
        let copied = copied_path(&compiled.workspace, compiled.temporary.path(), path)?;
        write_scratch_file(compiled.temporary.path(), &copied, original.as_bytes()).map_err(
            |error| run_error(format!("could not restore {}: {error}", copied.display())),
        )?;
        let permissions = fs::metadata(path)
            .map_err(|error| run_error(format!("could not inspect {}: {error}", path.display())))?
            .permissions();
        fs::set_permissions(&copied, permissions).map_err(|error| {
            run_error(format!(
                "could not restore permissions on {}: {error}",
                copied.display()
            ))
        })?;
    }
    let snapshot = capture_scratch_snapshot(compiled.temporary.path())?;
    let warm = WarmBuilds::default();
    let scratch = WorkerScratch {
        temporary: compiled.temporary.take(),
        workspace_root: compiled.workspace.root.clone(),
        layout_root: compiled.workspace.layout_root.clone(),
        copied_workspace: compiled.copied_workspace.clone(),
        dirty: None,
        crate_prefixes: compiled.workspace.crate_prefixes.clone(),
        snapshot,
    };
    warm.insert(scratch)?;
    let indices: Vec<usize> = fallback_items.iter().map(|item| item.index).collect();
    let candidates: Vec<MutationCandidate> = fallback_items
        .into_iter()
        .map(|item| item.candidate)
        .collect();
    let mut fallback_exec = run_context.execution.clone();
    fallback_exec.cargo_profile = CargoTestProfile::SchemataFast;
    let workers = active_worker_count(candidates.len(), &fallback_exec, run_context.controls);
    fallback_exec.build_jobs = NonZeroUsize::new(cargo_build_jobs(workers));
    let raw_results = if workers < 2 {
        test_candidates_sequential(
            candidates,
            run_context.fallback_timeout,
            &fallback_exec,
            run_context.controls,
            run_context.counters,
            &warm,
        )?
    } else {
        warm.seed_each_worker()?;
        test_candidates_in_parallel(
            candidates,
            workers,
            run_context.fallback_timeout,
            &fallback_exec,
            run_context.controls,
            run_context.counters,
            &warm,
        )?
    };
    Ok(indices
        .into_iter()
        .zip(raw_results)
        .map(|(index, result)| IndexedResult { index, result })
        .collect())
}

fn schemata_outcome_state(
    outcome: SchemataExecOutcome,
    timeout: Duration,
) -> (MutationState, Option<String>) {
    match outcome {
        SchemataExecOutcome::Escaped => (MutationState::Escaped, None),
        SchemataExecOutcome::Killed => (MutationState::Killed, None),
        SchemataExecOutcome::TimedOut => (
            MutationState::Errored,
            Some(format!(
                "cargo test timed out after {} seconds",
                timeout.as_secs()
            )),
        ),
        SchemataExecOutcome::Unsupported => (MutationState::Errored, None),
    }
}

fn finalize_candidate(
    candidate: MutationCandidate,
    state: MutationState,
    error: Option<String>,
    execution: &TestExecution,
    controls: &ExecutionControls,
    counters: &ProgressCounters,
) -> MutationResult {
    log_candidate_start(execution, &candidate);
    finalize_candidate_after_start(candidate, state, error, execution, controls, counters)
}

fn finalize_candidate_after_start(
    candidate: MutationCandidate,
    state: MutationState,
    error: Option<String>,
    execution: &TestExecution,
    controls: &ExecutionControls,
    counters: &ProgressCounters,
) -> MutationResult {
    log_candidate_finish(execution, controls, &candidate, state);
    counters.record(state);
    MutationResult {
        source: candidate.evidence.source,
        source_root: candidate.workspace.source_root.clone(),
        stable_id: candidate.evidence.stable_id.into_string(),
        blacklist_checksum: candidate.evidence.blacklist_checksum.into_string(),
        line: candidate.evidence.line,
        mutator: candidate.mutator,
        diff: candidate.evidence.diff,
        state,
        error,
    }
}

fn validate_adaptive_timeout(
    execution: &TestExecution,
    controls: &ExecutionControls,
) -> Result<(), RunError> {
    if controls.timeout_coefficient.is_some() && !execution.uses_cargo() {
        return Err(run_error(
            "adaptive timeout requires the Cargo test command",
        ));
    }
    Ok(())
}

fn generated_result(candidate: &MutationCandidate) -> MutationResult {
    MutationResult {
        source: candidate.evidence.source.clone(),
        source_root: candidate.workspace.source_root.clone(),
        stable_id: candidate.evidence.stable_id.as_str().to_owned(),
        blacklist_checksum: candidate.evidence.blacklist_checksum.as_str().to_owned(),
        line: candidate.evidence.line,
        mutator: candidate.mutator.clone(),
        diff: candidate.evidence.diff.clone(),
        state: MutationState::Generated,
        error: None,
    }
}

fn adaptive_timeout(
    fixed_timeout: Duration,
    coefficient: Option<f64>,
    clean_test_duration: Duration,
) -> Duration {
    let Some(coefficient) = coefficient else {
        return fixed_timeout;
    };
    let seconds = (clean_test_duration.as_secs_f64() * coefficient)
        .ceil()
        .max(1.0);
    if seconds >= u64::MAX as f64 {
        Duration::from_secs(u64::MAX)
    } else {
        Duration::from_secs(seconds as u64)
    }
}

fn selected_mutation_plan(
    plan: MutationPlan,
    stable_id: Option<&str>,
) -> Result<MutationPlan, RunError> {
    let Some(stable_id) = stable_id else {
        return Ok(plan);
    };
    let stable_id = StableMutantId::parse(stable_id).ok_or_else(|| {
        run_error("mutant ID must be a 32-character lower-case hexadecimal value")
    })?;
    let candidates = plan
        .candidates
        .into_iter()
        .filter(|candidate| candidate.evidence.stable_id == stable_id)
        .collect::<Vec<_>>();
    match candidates.len() {
        0 => Err(run_error(format!(
            "could not find mutant ID {}",
            stable_id.as_str()
        ))),
        1 => Ok(MutationPlan {
            workspaces: candidates
                .iter()
                .map(|candidate| candidate.workspace.clone())
                .collect(),
            candidates,
        }),
        _ => Err(run_error(format!(
            "mutant ID {} identifies more than one mutant",
            stable_id.as_str()
        ))),
    }
}

fn test_clean_workspaces(
    workspaces: &[Arc<Workspace>],
    timeout: Duration,
    execution: &TestExecution,
) -> Result<CleanSuite, RunError> {
    let mut groups = BTreeMap::<PathBuf, Vec<&Workspace>>::new();
    let mut tested_manifests = BTreeSet::new();
    for workspace in workspaces {
        if !tested_manifests.insert(workspace.manifest.clone()) {
            continue;
        }
        groups
            .entry(workspace.root.clone())
            .or_default()
            .push(workspace);
    }
    let mut longest = Duration::ZERO;
    let warm = WarmBuilds::default();
    for group in groups.into_values() {
        stop_if_interrupted()?;
        let (duration, scratch) = test_clean_layout(&group, timeout, execution)?;
        longest = longest.max(duration);
        warm.insert(scratch)?;
    }
    Ok(CleanSuite {
        duration: longest,
        warm,
    })
}

fn test_clean_layout(
    workspaces: &[&Workspace],
    timeout: Duration,
    execution: &TestExecution,
) -> Result<(Duration, WorkerScratch), RunError> {
    let workspace = workspaces
        .first()
        .copied()
        .ok_or_else(|| run_error("clean suite needs at least one workspace"))?;
    let temporary = TemporaryWorkspace::create()?;
    let copied_workspace = copy_workspace(workspace, temporary.path())?;
    let snapshot = capture_scratch_snapshot(temporary.path())?;
    let mut longest = Duration::ZERO;
    for package in workspaces {
        stop_if_interrupted()?;
        let outcome = run_cargo_command(
            temporary.path(),
            &copied_workspace,
            package,
            timeout,
            execution,
            None,
        )?;
        match outcome.outcome {
            CargoOutcome::Passed => longest = longest.max(outcome.duration),
            CargoOutcome::Failed(detail) => {
                return Err(run_error(format!(
                    "clean cargo test failed: {}",
                    cargo_detail(detail)
                )));
            }
            CargoOutcome::TimedOut => {
                return Err(run_error(format!(
                    "clean cargo test timed out after {} seconds",
                    timeout.as_secs()
                )));
            }
        }
    }
    let mut crate_prefixes = BTreeSet::new();
    for w in workspaces {
        crate_prefixes.extend(w.crate_prefixes.iter().cloned());
    }
    let crate_prefixes: Vec<String> = crate_prefixes.into_iter().collect();
    let mut scratch = WorkerScratch {
        temporary,
        workspace_root: workspace.root.clone(),
        layout_root: workspace.layout_root.clone(),
        copied_workspace,
        dirty: None,
        crate_prefixes,
        snapshot,
    };
    scratch.reset_after_mutant()?;
    Ok((longest, scratch))
}

#[cfg(unix)]
struct InterruptGuard {
    previous: libc::sighandler_t,
}

#[cfg(unix)]
impl Drop for InterruptGuard {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.previous);
        }
    }
}

#[cfg(unix)]
fn prepare_interrupt_handling() -> Result<InterruptGuard, RunError> {
    MUTATION_RUN_INTERRUPTED.store(false, Ordering::SeqCst);
    let handler = record_interrupt as *const () as usize;
    let previous = unsafe { libc::signal(libc::SIGINT, handler) };
    if previous == libc::SIG_ERR {
        return Err(run_error(format!(
            "could not handle mutation run interrupts: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(InterruptGuard { previous })
}

#[cfg(windows)]
struct InterruptGuard;

#[cfg(windows)]
impl Drop for InterruptGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                Some(record_console_interrupt),
                0,
            );
        }
    }
}

#[cfg(windows)]
fn prepare_interrupt_handling() -> Result<InterruptGuard, RunError> {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    MUTATION_RUN_INTERRUPTED.store(false, Ordering::SeqCst);
    let installed = unsafe { SetConsoleCtrlHandler(Some(record_console_interrupt), 1) };
    if installed == 0 {
        return Err(run_error(format!(
            "could not handle mutation run interrupts: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(InterruptGuard)
}

#[cfg(not(any(unix, windows)))]
struct InterruptGuard;

#[cfg(not(any(unix, windows)))]
fn prepare_interrupt_handling() -> Result<InterruptGuard, RunError> {
    Err(run_error(
        "mutation run interrupts are not supported on this platform",
    ))
}

#[cfg(unix)]
extern "C" fn record_interrupt(_: libc::c_int) {
    MUTATION_RUN_INTERRUPTED.store(true, Ordering::SeqCst);
}

#[cfg(windows)]
unsafe extern "system" fn record_console_interrupt(control_type: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};

    if control_type == CTRL_C_EVENT || control_type == CTRL_BREAK_EVENT {
        MUTATION_RUN_INTERRUPTED.store(true, Ordering::SeqCst);
        1
    } else {
        0
    }
}

#[cfg(any(unix, windows))]
fn mutation_run_was_interrupted() -> bool {
    MUTATION_RUN_INTERRUPTED.load(Ordering::SeqCst)
}

#[cfg(not(any(unix, windows)))]
fn mutation_run_was_interrupted() -> bool {
    false
}

fn stop_if_interrupted() -> Result<(), RunError> {
    if mutation_run_was_interrupted() {
        Err(run_error("mutation run interrupted"))
    } else {
        Ok(())
    }
}

fn mutation_plan(
    targets: &[String],
    registry: &Registry,
    filters: &SourceFilters,
    changed_lines: Option<&ChangedLines>,
    blacklist: &mut Blacklist,
) -> Result<MutationPlan, RunError> {
    let (sources, discovered_metadata) =
        find_rust_sources_with_metadata(targets).map_err(source_error)?;
    if sources.is_empty() {
        return Err(run_error(
            "could not find any suitable Rust production source files",
        ));
    }
    let mut workspaces = Vec::new();
    let mut candidates = Vec::new();
    let mut metadata_cache: Vec<CachedMetadata> = discovered_metadata
        .into_iter()
        .map(CachedMetadata::new)
        .collect();
    let mut workspace_cache = Vec::new();
    for source in sources {
        let source = fs::canonicalize(&source).map_err(|error| {
            run_error(format!("could not resolve {}: {error}", source.display()))
        })?;
        if let Some(lines) = changed_lines {
            lines.validate_source(&source).map_err(run_error)?;
        }
        if !filters.allows_source_before_workspace(&source) {
            continue;
        }
        let workspace = workspace_for(&source, &mut metadata_cache, &mut workspace_cache)?;
        if !filters.allows_source(&source, &workspace.source_root) {
            continue;
        }
        let loaded = load_source_for_plan(&source)?;
        let text = loaded.text();
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let starts = crate::evidence::line_starts(&lines);
        let parsed = loaded.parsed();
        let source_filter = filters
            .for_source(&source, text, parsed, Some(&starts))
            .map_err(run_error)?;
        if source_filter.skips_source() {
            continue;
        }
        let source_rel = relative_source_path(&source, &workspace.source_root)?;
        let source_name = portable_path_str(&source_rel);
        workspaces.push(workspace.clone());
        let scope = CandidateScope {
            workspace: &workspace,
            source: &source,
            source_rel: &source_rel,
            source_name: &source_name,
            text,
            lines: &lines,
            line_starts: &starts,
            filter: &source_filter,
            parsed,
            changed_lines,
        };
        let before_file = candidates.len();
        add_source_candidates(&mut candidates, registry, &scope, blacklist)?;
        deduplicate_file_candidates(&mut candidates, before_file);
    }
    Ok(MutationPlan {
        workspaces,
        candidates,
    })
}

enum LoadedSource {
    Cached(std::rc::Rc<String>, Option<std::rc::Rc<syn::File>>),
    Owned(String, Option<syn::File>),
}

impl LoadedSource {
    fn text(&self) -> &str {
        match self {
            Self::Cached(text, _) => text.as_str(),
            Self::Owned(text, _) => text.as_str(),
        }
    }

    fn parsed(&self) -> Option<&syn::File> {
        match self {
            Self::Cached(_, parsed) => parsed.as_deref(),
            Self::Owned(_, parsed) => parsed.as_ref(),
        }
    }
}

fn load_source_for_plan(source: &Path) -> Result<LoadedSource, RunError> {
    if let Some((text, parsed)) = take_cached_source(source) {
        return Ok(LoadedSource::Cached(text, parsed));
    }
    let text = fs::read_to_string(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?;
    let parsed = syn::parse_file(&text).ok();
    Ok(LoadedSource::Owned(text, parsed))
}

fn relative_source_path(source: &Path, source_root: &Path) -> Result<PathBuf, RunError> {
    source
        .strip_prefix(source_root)
        .map(Path::to_path_buf)
        .map_err(|_| {
            run_error(format!(
                "path is outside the stable source root: {}",
                source.display()
            ))
        })
}

fn deduplicate_file_candidates(candidates: &mut Vec<MutationCandidate>, start_index: usize) {
    let mut seen = HashSet::<(usize, usize, String)>::with_capacity(
        candidates.len().saturating_sub(start_index),
    );
    let end = candidates.len();
    let mut write = start_index;
    for read in start_index..end {
        let (range, replacement) = candidates[read].mutation.identity();
        if seen.insert((range.start, range.end, replacement.to_owned())) {
            if write != read {
                candidates.swap(write, read);
            }
            write += 1;
        }
    }
    candidates.truncate(write);
}

struct CachedMetadata {
    metadata: Metadata,
    package_roots: Vec<(PathBuf, usize, usize)>,
}

impl CachedMetadata {
    fn new(metadata: Metadata) -> Self {
        let mut package_roots = Vec::new();
        for (pkg_index, package) in metadata.packages.iter().enumerate() {
            if !metadata.workspace_members.contains(&package.id) {
                continue;
            }
            for target in &package.targets {
                let Some(parent) = target.src_path.parent() else {
                    continue;
                };
                if let Ok(canonical) = fs::canonicalize(parent.as_std_path()) {
                    let depth = canonical.components().count();
                    package_roots.push((canonical, depth, pkg_index));
                }
            }
        }
        Self {
            metadata,
            package_roots,
        }
    }

    fn package_for(&self, source: &Path) -> Result<CargoPackage, RunError> {
        let pkg_index = self
            .package_roots
            .iter()
            .filter(|(root, _, _)| source.starts_with(root))
            .max_by_key(|(_, depth, _)| *depth)
            .map(|(_, _, pkg_index)| *pkg_index)
            .ok_or_else(|| {
                run_error(format!(
                    "could not find the Cargo package that owns {}",
                    source.display()
                ))
            })?;
        let package = &self.metadata.packages[pkg_index];
        let manifest = fs::canonicalize(package.manifest_path.as_std_path()).map_err(|error| {
            run_error(format!(
                "could not resolve {}: {error}",
                package.manifest_path
            ))
        })?;
        Ok(CargoPackage {
            manifest,
            name: package.name.to_string(),
        })
    }
}

fn workspace_for(
    source: &Path,
    metadata_cache: &mut Vec<CachedMetadata>,
    workspace_cache: &mut Vec<Arc<Workspace>>,
) -> Result<Arc<Workspace>, RunError> {
    let cached = if let Some(cached) = metadata_cache
        .iter()
        .find(|cached| cached.package_for(source).is_ok())
    {
        cached
    } else {
        let directory = source.parent().ok_or_else(|| {
            run_error(format!(
                "source file has no parent directory: {}",
                source.display()
            ))
        })?;
        let metadata = metadata_for_directory(directory, source).or_else(|_| {
            let current = env::current_dir().map_err(|error| {
                run_error(format!("could not read the current directory: {error}"))
            })?;
            metadata_for_directory(&current, source)
        })?;
        metadata_cache.push(CachedMetadata::new(metadata));
        metadata_cache
            .last()
            .expect("metadata cache must contain the inserted value")
    };
    let package = cached.package_for(source)?;
    if let Some(workspace) = workspace_cache.iter().find(|workspace| {
        workspace.manifest == package.manifest && source.starts_with(&workspace.root)
    }) {
        return Ok(workspace.clone());
    }
    let workspace = Arc::new(workspace_from_metadata(source, &cached.metadata, package)?);
    workspace_cache.push(workspace.clone());
    Ok(workspace)
}

fn workspace_from_metadata(
    source: &Path,
    metadata: &Metadata,
    package: CargoPackage,
) -> Result<Workspace, RunError> {
    let root = fs::canonicalize(metadata.workspace_root.as_std_path()).map_err(|error| {
        run_error(format!(
            "could not resolve Cargo workspace for {}: {error}",
            source.display()
        ))
    })?;
    let source_root = common_ancestor(&[root.clone(), source.to_path_buf()])?;
    let (configurations, cargo_home) = cargo_configurations(&root)?;
    let CopyPaths {
        mut roots,
        manifests,
        build_targets,
    } = copy_paths_for(metadata, &root, source)?;
    roots.extend(configuration_paths(&configurations)?);
    let copy_paths = copy_roots(roots.into_iter().collect());
    let excluded_copy_roots = excluded_copy_roots(&manifests, &build_targets)?;
    let mut layout_paths = copy_paths.clone();
    layout_paths.extend(configurations.iter().cloned());
    let layout_root = common_ancestor(&layout_paths)?;
    let crate_prefixes = target_artifact_prefixes(metadata, &manifests, &package);
    Ok(Workspace {
        root,
        source_root,
        manifest: package.manifest,
        package_name: package.name,
        layout_root,
        copy_paths,
        configurations,
        cargo_home,
        excluded_copy_roots,
        manifests,
        crate_prefixes,
    })
}

fn target_artifact_prefixes(
    metadata: &Metadata,
    manifests: &[PathBuf],
    package: &CargoPackage,
) -> Vec<String> {
    let manifests: BTreeSet<&Path> = manifests.iter().map(PathBuf::as_path).collect();
    let mut names = BTreeSet::new();
    names.insert(package.name.clone());
    for pkg in &metadata.packages {
        if manifests.contains(pkg.manifest_path.as_std_path()) {
            names.insert(pkg.name.to_string());
            for target in &pkg.targets {
                names.insert(target.name.clone());
            }
        }
    }
    let mut prefixes = BTreeSet::new();
    for name in names {
        let normalized = name.replace('-', "_");
        prefixes.insert(format!("lib{name}"));
        prefixes.insert(format!("lib{normalized}"));
        prefixes.insert(normalized);
        prefixes.insert(name);
    }
    prefixes.into_iter().collect()
}

fn excluded_copy_roots(
    manifests: &[PathBuf],
    build_targets: &[PathBuf],
) -> Result<Vec<PathBuf>, RunError> {
    let mut excluded = BTreeSet::new();
    for build_target in build_targets.iter().filter(|path| path.exists()) {
        excluded.insert(fs::canonicalize(build_target).map_err(|error| {
            run_error(format!(
                "could not resolve Cargo target directory {}: {error}",
                build_target.display()
            ))
        })?);
    }
    for root in manifests.iter().filter_map(|manifest| manifest.parent()) {
        for name in [".cargo", ".git"] {
            let path = root.join(name);
            if path.exists() {
                excluded.insert(fs::canonicalize(&path).map_err(|error| {
                    run_error(format!("could not resolve {}: {error}", path.display()))
                })?);
            }
        }
    }
    Ok(excluded.into_iter().collect())
}

fn metadata_target_directory(metadata: &Metadata) -> Result<PathBuf, RunError> {
    let target = metadata.target_directory.as_std_path();
    if target.exists() {
        fs::canonicalize(target)
            .map_err(|error| run_error(format!("could not resolve {}: {error}", target.display())))
    } else {
        Ok(target.to_path_buf())
    }
}

fn metadata_for_directory(directory: &Path, source: &Path) -> Result<Metadata, RunError> {
    MetadataCommand::new()
        .current_dir(directory)
        .no_deps()
        .exec()
        .map_err(|error| {
            run_error(format!(
                "could not find a Cargo workspace for {}: {error}",
                source.display()
            ))
        })
}

struct CargoPackage {
    manifest: PathBuf,
    name: String,
}

fn copy_paths_for(metadata: &Metadata, root: &Path, source: &Path) -> Result<CopyPaths, RunError> {
    let mut paths = BTreeSet::new();
    let mut manifests = BTreeSet::new();
    let mut build_targets = BTreeSet::new();
    paths.insert(root.to_path_buf());
    let root_manifest = root.join("Cargo.toml");
    if root_manifest.is_file() {
        manifests.insert(fs::canonicalize(&root_manifest).map_err(|error| {
            run_error(format!(
                "could not resolve {}: {error}",
                root_manifest.display()
            ))
        })?);
    }
    let mut dependency_paths = Vec::new();
    add_metadata_paths(
        &mut paths,
        &mut dependency_paths,
        &mut manifests,
        &mut build_targets,
        metadata,
    )?;
    while let Some(path) = dependency_paths.pop() {
        if paths.contains(&path) {
            continue;
        }
        let manifest = path.join("Cargo.toml");
        let dependency_metadata = MetadataCommand::new()
            .manifest_path(&manifest)
            .no_deps()
            .exec()
            .map_err(|error| {
                run_error(format!(
                    "could not read local dependency {}: {error}",
                    path.display()
                ))
            })?;
        add_metadata_paths(
            &mut paths,
            &mut dependency_paths,
            &mut manifests,
            &mut build_targets,
            &dependency_metadata,
        )?;
    }
    add_manifest_paths(&mut paths, &mut manifests)?;
    paths.insert(source.to_path_buf());
    Ok(CopyPaths {
        roots: copy_roots(paths),
        manifests: manifests.into_iter().collect(),
        build_targets: build_targets.into_iter().collect(),
    })
}

struct CopyPaths {
    roots: Vec<PathBuf>,
    manifests: Vec<PathBuf>,
    build_targets: Vec<PathBuf>,
}

fn add_manifest_paths(
    paths: &mut BTreeSet<PathBuf>,
    manifests: &mut BTreeSet<PathBuf>,
) -> Result<(), RunError> {
    let mut inspected = BTreeSet::new();
    loop {
        let discovered = paths
            .iter()
            .map(|path| path.join("Cargo.toml"))
            .filter(|path| path.is_file() && inspected.insert(path.clone()))
            .collect::<Vec<_>>();
        if discovered.is_empty() {
            return Ok(());
        }
        for manifest in discovered {
            let manifest = fs::canonicalize(&manifest).map_err(|error| {
                run_error(format!("could not resolve {}: {error}", manifest.display()))
            })?;
            manifests.insert(manifest.clone());
            let text = fs::read_to_string(&manifest).map_err(|error| {
                run_error(format!("could not read {}: {error}", manifest.display()))
            })?;
            let value = toml::from_str::<toml::Value>(&text).map_err(|error| {
                run_error(format!("could not read {}: {error}", manifest.display()))
            })?;
            collect_manifest_paths(
                &value,
                manifest.parent().expect("manifest must have a parent"),
                paths,
                &[],
            )?;
        }
    }
}

fn collect_manifest_paths(
    value: &toml::Value,
    directory: &Path,
    paths: &mut BTreeSet<PathBuf>,
    sections: &[String],
) -> Result<(), RunError> {
    match value {
        toml::Value::Table(table) => {
            for (name, value) in table {
                if is_manifest_path_value(name, sections) {
                    add_manifest_path(value, directory, paths)?;
                }
                let mut nested_sections = sections.to_vec();
                nested_sections.push(name.to_owned());
                collect_manifest_paths(value, directory, paths, &nested_sections)?;
            }
        }
        toml::Value::Array(values) => {
            for value in values {
                collect_manifest_paths(value, directory, paths, sections)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn add_manifest_path(
    value: &toml::Value,
    directory: &Path,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<(), RunError> {
    let Some(path) = value.as_str() else {
        return Ok(());
    };
    let path = Path::new(path);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        directory.join(path)
    };
    if path.exists() {
        paths.insert(fs::canonicalize(&path).map_err(|error| {
            run_error(format!("could not resolve {}: {error}", path.display()))
        })?);
    }
    Ok(())
}

fn is_cargo_manifest_path(sections: &[String]) -> bool {
    is_cargo_dependency_path(sections) || is_cargo_target_path(sections)
}

fn is_manifest_path_value(name: &str, sections: &[String]) -> bool {
    (name == "path" && is_cargo_manifest_path(sections))
        || (name == "build" && sections == ["package"])
}

fn is_cargo_dependency_path(sections: &[String]) -> bool {
    match sections.first().map(String::as_str) {
        Some("dependencies" | "dev-dependencies" | "build-dependencies" | "patch" | "replace") => {
            true
        }
        Some("workspace") => sections
            .get(1)
            .is_some_and(|section| is_dependency_section(section)),
        Some("target") => sections
            .get(2)
            .is_some_and(|section| is_dependency_section(section)),
        _ => false,
    }
}

fn is_dependency_section(section: &str) -> bool {
    matches!(
        section,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    )
}

fn is_cargo_target_path(sections: &[String]) -> bool {
    matches!(
        sections.first().map(String::as_str),
        Some("lib" | "bin" | "test" | "bench" | "example")
    )
}

fn add_metadata_paths(
    paths: &mut BTreeSet<PathBuf>,
    dependency_paths: &mut Vec<PathBuf>,
    manifests: &mut BTreeSet<PathBuf>,
    build_targets: &mut BTreeSet<PathBuf>,
    metadata: &Metadata,
) -> Result<(), RunError> {
    build_targets.insert(metadata_target_directory(metadata)?);
    for package in &metadata.packages {
        if !metadata.workspace_members.contains(&package.id) {
            continue;
        }
        manifests.insert(
            fs::canonicalize(package.manifest_path.as_std_path()).map_err(|error| {
                run_error(format!(
                    "could not resolve {}: {error}",
                    package.manifest_path
                ))
            })?,
        );
        let package_root = package
            .manifest_path
            .parent()
            .expect("manifest must have a parent");
        paths.insert(
            fs::canonicalize(package_root).map_err(|error| {
                run_error(format!("could not resolve {}: {error}", package_root))
            })?,
        );
        for target in &package.targets {
            let target_root = target
                .src_path
                .parent()
                .expect("target source must have a parent");
            paths.insert(fs::canonicalize(target_root).map_err(|error| {
                run_error(format!("could not resolve {}: {error}", target_root))
            })?);
        }
        for dependency in &package.dependencies {
            if let Some(path) = &dependency.path {
                dependency_paths.push(fs::canonicalize(path).map_err(|error| {
                    run_error(format!(
                        "could not resolve local dependency {path}: {error}"
                    ))
                })?);
            }
        }
    }
    Ok(())
}

fn copy_roots(paths: BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let mut roots = paths.into_iter().collect::<Vec<_>>();
    roots.sort_by_key(|path| path.components().count());
    roots
        .iter()
        .filter(|path| {
            !roots
                .iter()
                .any(|root| root != *path && path.starts_with(root))
        })
        .cloned()
        .collect()
}

fn common_ancestor(paths: &[PathBuf]) -> Result<PathBuf, RunError> {
    let Some(first) = paths.first() else {
        return Err(run_error(
            "could not determine an isolated workspace layout",
        ));
    };
    first
        .ancestors()
        .find(|ancestor| paths.iter().all(|path| path.starts_with(ancestor)))
        .map(Path::to_path_buf)
        .ok_or_else(|| run_error("could not determine an isolated workspace layout"))
}

fn cargo_configurations(root: &Path) -> Result<(Vec<PathBuf>, Option<PathBuf>), RunError> {
    let mut pending = root
        .ancestors()
        .filter_map(|directory| active_cargo_configuration(&directory.join(".cargo")))
        .collect::<Vec<_>>();
    let cargo_home = cargo_home_directory()?;
    let active_home = cargo_home.as_deref().and_then(active_cargo_configuration);
    let has_active_home = active_home.is_some();
    pending.extend(active_home);
    let mut seen = BTreeSet::new();
    let mut configurations = Vec::new();
    while let Some(configuration) = pending.pop() {
        let configuration = fs::canonicalize(&configuration).map_err(|error| {
            run_error(format!(
                "could not resolve Cargo configuration {}: {error}",
                configuration.display()
            ))
        })?;
        if !seen.insert(configuration.clone()) {
            continue;
        }
        let text = fs::read_to_string(&configuration).map_err(|error| {
            run_error(format!(
                "could not read Cargo configuration {}: {error}",
                configuration.display()
            ))
        })?;
        let value = toml::from_str::<toml::Value>(&text).map_err(|error| {
            run_error(format!(
                "could not parse Cargo configuration {}: {error}",
                configuration.display()
            ))
        })?;
        pending.extend(configuration_includes(&value, &configuration)?);
        configurations.push(configuration);
    }
    configurations.sort();
    Ok((configurations, cargo_home.filter(|_| has_active_home)))
}

fn active_cargo_configuration(directory: &Path) -> Option<PathBuf> {
    let extensionless = directory.join("config");
    if extensionless.is_file() {
        return Some(extensionless);
    }
    let toml = directory.join("config.toml");
    toml.is_file().then_some(toml)
}

fn cargo_home_directory() -> Result<Option<PathBuf>, RunError> {
    let configured = env::var_os("CARGO_HOME").map(PathBuf::from);
    #[cfg(unix)]
    let default = || env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo"));
    #[cfg(windows)]
    let default = || env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo"));
    #[cfg(not(any(unix, windows)))]
    let default = || None;
    let Some(mut cargo_home) = configured.or_else(default) else {
        return Ok(None);
    };
    if cargo_home.is_relative() {
        cargo_home = env::current_dir()
            .map_err(|error| run_error(format!("could not read the current directory: {error}")))?
            .join(cargo_home);
    }
    if !cargo_home.is_dir() {
        return Ok(None);
    }
    fs::canonicalize(&cargo_home).map(Some).map_err(|error| {
        run_error(format!(
            "could not resolve Cargo home {}: {error}",
            cargo_home.display()
        ))
    })
}

fn configuration_includes(
    value: &toml::Value,
    configuration: &Path,
) -> Result<Vec<PathBuf>, RunError> {
    let Some(values) = value
        .as_table()
        .and_then(|table| table.get("include"))
        .and_then(toml::Value::as_array)
    else {
        return Ok(Vec::new());
    };
    let directory = configuration
        .parent()
        .expect("Cargo configuration must have a parent");
    let mut includes = Vec::new();
    for value in values {
        let (path, optional) = if let Some(path) = value.as_str() {
            (path, false)
        } else if let Some(table) = value.as_table() {
            let path = table
                .get("path")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| {
                    run_error(format!(
                        "Cargo configuration include has no path in {}",
                        configuration.display()
                    ))
                })?;
            let optional = table
                .get("optional")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            (path, optional)
        } else {
            return Err(run_error(format!(
                "Cargo configuration include is invalid in {}",
                configuration.display()
            )));
        };
        let path = directory.join(path);
        if path.is_file() {
            includes.push(path);
        } else if !optional {
            return Err(run_error(format!(
                "Cargo configuration include does not exist: {}",
                path.display()
            )));
        }
    }
    Ok(includes)
}

fn configuration_paths(configurations: &[PathBuf]) -> Result<Vec<PathBuf>, RunError> {
    let mut paths = BTreeSet::new();
    for configuration in configurations {
        let text = fs::read_to_string(configuration).map_err(|error| {
            run_error(format!(
                "could not read Cargo configuration {}: {error}",
                configuration.display()
            ))
        })?;
        let value = toml::from_str::<toml::Value>(&text).map_err(|error| {
            run_error(format!(
                "could not parse Cargo configuration {}: {error}",
                configuration.display()
            ))
        })?;
        let base = configuration
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| {
                run_error(format!(
                    "Cargo configuration has no value base: {}",
                    configuration.display()
                ))
            })?;
        let dependency_base = configuration
            .parent()
            .expect("Cargo configuration must have a parent");
        collect_configuration_paths(&value, base, dependency_base, &mut paths)?;
    }
    Ok(paths.into_iter().collect())
}

fn collect_configuration_paths(
    value: &toml::Value,
    directory: &Path,
    dependency_directory: &Path,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<(), RunError> {
    let Some(table) = value.as_table() else {
        return Ok(());
    };
    add_configuration_values(table.get("paths"), directory, paths)?;
    if let Some(build) = table.get("build").and_then(toml::Value::as_table) {
        add_configuration_values(build.get("target"), directory, paths)?;
    }
    if let Some(target) = table.get("target").and_then(toml::Value::as_table) {
        for settings in target.values().filter_map(toml::Value::as_table) {
            add_configuration_executable(settings.get("runner"), directory, paths)?;
            add_configuration_executable(settings.get("linker"), directory, paths)?;
        }
    }
    add_configuration_table_paths(table.get("patch"), dependency_directory, paths)?;
    add_configuration_table_paths(table.get("replace"), dependency_directory, paths)?;
    Ok(())
}

fn add_configuration_table_paths(
    value: Option<&toml::Value>,
    directory: &Path,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<(), RunError> {
    let Some(table) = value.and_then(toml::Value::as_table) else {
        return Ok(());
    };
    add_configuration_values(table.get("path"), directory, paths)?;
    for child in table.values() {
        add_configuration_table_paths(Some(child), directory, paths)?;
    }
    Ok(())
}

fn add_configuration_executable(
    value: Option<&toml::Value>,
    directory: &Path,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<(), RunError> {
    let Some(value) = value else {
        return Ok(());
    };
    if let Some(command) = value.as_str() {
        if let Some(program) = command.split_whitespace().next() {
            add_configuration_path(program, directory, paths)?;
        }
    } else if let Some(program) = value
        .as_array()
        .and_then(|values| values.first())
        .and_then(toml::Value::as_str)
    {
        add_configuration_path(program, directory, paths)?;
    }
    Ok(())
}

fn add_configuration_values(
    value: Option<&toml::Value>,
    directory: &Path,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<(), RunError> {
    let Some(value) = value else {
        return Ok(());
    };
    if let Some(path) = value.as_str() {
        add_configuration_path(path, directory, paths)?;
    } else if let Some(values) = value.as_array() {
        for value in values {
            if let Some(path) = value.as_str() {
                add_configuration_path(path, directory, paths)?;
            }
        }
    }
    Ok(())
}

fn add_configuration_path(
    value: &str,
    directory: &Path,
    paths: &mut BTreeSet<PathBuf>,
) -> Result<(), RunError> {
    let path = Path::new(value);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        directory.join(path)
    };
    if path.exists() {
        paths.insert(fs::canonicalize(&path).map_err(|error| {
            run_error(format!("could not resolve {}: {error}", path.display()))
        })?);
    }
    Ok(())
}

fn source_error(error: SourceError) -> RunError {
    run_error(error.to_string())
}

struct CandidateScope<'a> {
    workspace: &'a Arc<Workspace>,
    source: &'a Path,
    source_rel: &'a Path,
    source_name: &'a str,
    text: &'a str,
    lines: &'a [&'a str],
    line_starts: &'a [usize],
    filter: &'a SourceFilter,
    parsed: Option<&'a syn::File>,
    changed_lines: Option<&'a ChangedLines>,
}

fn add_source_candidates(
    candidates: &mut Vec<MutationCandidate>,
    registry: &Registry,
    scope: &CandidateScope<'_>,
    blacklist: &mut Blacklist,
) -> Result<(), RunError> {
    let Some(file) = scope.parsed else {
        return Ok(());
    };
    let fused_mask = enabled_fused_mask(registry);
    let mut fused_buckets: Option<[Vec<Mutation>; FUSED_COUNT]> = (fused_mask.count_ones() >= 2)
        .then(|| collect_fused_mutations(scope.text, file, fused_mask));
    for name in registry.names() {
        let syntax_is_guaranteed = registry.guarantees_valid_syntax(name);
        let mutations = if let (true, Some(buckets), Some(slot)) = (
            syntax_is_guaranteed,
            fused_buckets.as_mut(),
            fused_slot(name),
        ) {
            std::mem::take(&mut buckets[slot])
        } else {
            let mutator = registry
                .get(name)
                .expect("registered mutator name must resolve to a mutator");
            if syntax_is_guaranteed {
                mutator.mutations_from_parsed(scope.text, file)
            } else {
                mutator.mutations(scope.text)
            }
        };
        add_mutator_candidates(
            candidates,
            name,
            mutations,
            syntax_is_guaranteed,
            scope,
            blacklist,
        )?;
    }
    Ok(())
}

fn enabled_fused_mask(registry: &Registry) -> u32 {
    let mut mask = 0u32;
    for name in registry.names() {
        if registry.guarantees_valid_syntax(name) {
            if let Some(slot) = fused_slot(name) {
                mask |= 1u32 << slot;
            }
        }
    }
    mask
}

fn add_mutator_candidates(
    candidates: &mut Vec<MutationCandidate>,
    name: &str,
    mutations: Vec<Mutation>,
    syntax_is_guaranteed: bool,
    scope: &CandidateScope<'_>,
    blacklist: &mut Blacklist,
) -> Result<(), RunError> {
    let mut seen_stable_ids = HashSet::<[u8; 16]>::with_capacity(mutations.len());
    for mutation in mutations {
        let (range, replacement) = mutation.identity();
        if scope.text.get(range.clone()) == Some(replacement) {
            continue;
        }
        if !syntax_is_guaranteed && !custom_mutation_has_valid_syntax(&mutation, scope.text) {
            continue;
        }
        let allowed_by_filter = scope.filter.allows_mutation(name, &range);
        let input = EvidencePlanInput {
            source_rel: scope.source_rel,
            source_name: scope.source_name,
            mutator: name,
            mutation: &mutation,
            text: scope.text,
            source_lines: SourceLines {
                lines: scope.lines,
                starts: scope.line_starts,
            },
        };
        let Some(evidence) =
            plan_candidate_evidence(&input, &mut seen_stable_ids, |line, checksum| {
                allowed_by_filter
                    && scope
                        .changed_lines
                        .is_none_or(|lines| lines.includes(scope.source, line))
                    && !blacklist.contains(checksum)
            })
        else {
            continue;
        };
        candidates.push(MutationCandidate {
            workspace: scope.workspace.clone(),
            source: scope.source.to_path_buf(),
            mutator: name.to_owned(),
            mutation,
            evidence,
            test_selection: CandidateTestSelection::FullSuite,
        });
    }
    Ok(())
}

fn custom_mutation_has_valid_syntax(mutation: &Mutation, text: &str) -> bool {
    mutation
        .apply(text)
        .is_some_and(|changed| syn::parse_file(&changed).is_ok())
}

fn test_candidate(
    candidate: MutationCandidate,
    timeout: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
    counters: &ProgressCounters,
    scratch: &mut Option<WorkerScratch>,
    warm: &WarmBuilds,
) -> MutationResult {
    log_candidate_start(execution, &candidate);
    let (state, error) =
        test_candidate_state(&candidate, timeout, execution, controls, scratch, warm)
            .unwrap_or_else(|error| (MutationState::Errored, Some(error.to_string())));
    log_candidate_finish(execution, controls, &candidate, state);
    counters.record(state);
    MutationResult {
        source: candidate.evidence.source,
        source_root: candidate.workspace.source_root.clone(),
        stable_id: candidate.evidence.stable_id.into_string(),
        blacklist_checksum: candidate.evidence.blacklist_checksum.into_string(),
        line: candidate.evidence.line,
        mutator: candidate.mutator,
        diff: candidate.evidence.diff,
        state,
        error,
    }
}

/// Prints the mutation about to run under `--verbose` or `--debug`.
///
/// `--debug` adds the mutator name and the test command, but never the
/// command environment, since that may hold secrets inherited from the
/// caller's shell.
fn log_candidate_start(execution: &TestExecution, candidate: &MutationCandidate) {
    if !execution.verbose && !execution.debug {
        return;
    }
    print_diagnostic(format_args!(
        "Mutate {} at line {}",
        candidate.source.display(),
        candidate.evidence.line
    ));
    if execution.debug {
        print_diagnostic(format_args!("Mutator {}", candidate.mutator));
        print_diagnostic(format_args!("Run {}", execution.command_description()));
    }
}

/// Prints the mutation result under `--debug`, honouring the same
/// silent/quiet/output-statuses filter as the final result summary.
fn log_candidate_finish(
    execution: &TestExecution,
    controls: &ExecutionControls,
    candidate: &MutationCandidate,
    state: MutationState,
) {
    if !execution.debug || !controls.filter.shows(state) {
        return;
    }
    print_diagnostic(format_args!(
        "Result {} for {}",
        state,
        candidate.evidence.stable_id.as_str()
    ));
}

/// Prints the effective worker count under `--verbose` or `--debug`.
fn log_worker_count(execution: &TestExecution, workers: usize) {
    if !execution.verbose && !execution.debug {
        return;
    }
    print_diagnostic(format_args!("Running with {workers} parallel worker(s)"));
}

fn print_diagnostic(message: fmt::Arguments<'_>) {
    let _ = writeln!(io::stdout().lock(), "{message}");
}

fn test_candidate_state(
    candidate: &MutationCandidate,
    timeout: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
    scratch: &mut Option<WorkerScratch>,
    warm: &WarmBuilds,
) -> Result<(MutationState, Option<String>), RunError> {
    stop_if_interrupted()?;
    if candidate.test_selection == CandidateTestSelection::NotCovered {
        return Ok((MutationState::NotCovered, None));
    }
    if reuses_worker_scratch(controls) {
        return test_candidate_with_scratch(candidate, timeout, execution, scratch, warm);
    }
    test_candidate_in_fresh_workspace(candidate, timeout, execution, controls)
}

fn reuses_worker_scratch(controls: &ExecutionControls) -> bool {
    !controls.no_exec && !controls.keep_temporary
}

fn test_candidate_in_fresh_workspace(
    candidate: &MutationCandidate,
    timeout: Duration,
    execution: &TestExecution,
    controls: &ExecutionControls,
) -> Result<(MutationState, Option<String>), RunError> {
    let temporary = TemporaryWorkspace::create()?;
    let keep_temporary = controls.keep_temporary || controls.no_exec;
    let temporary_path = keep_temporary.then(|| temporary.path().to_path_buf());
    let result = (|| {
        let workspace = copy_workspace(&candidate.workspace, temporary.path())?;
        if controls.no_exec {
            write_mutant(&candidate.workspace, temporary.path(), candidate)?;
            return Ok((MutationState::Generated, None));
        }
        match &execution.command {
            TestCommand::Cargo => {
                test_cargo_mutant(candidate, temporary.path(), &workspace, timeout, execution)
            }
            TestCommand::Custom(command) => test_custom_mutant(
                candidate,
                temporary.path(),
                &workspace,
                command,
                execution,
                timeout,
            ),
        }
    })();
    let result = add_mutation_area_to_error(result, temporary_path.as_deref());
    let (state, mut error) = temporary.finish(result, keep_temporary)?;
    if let Some(path) = temporary_path {
        let detail = mutation_area_detail(&path);
        error = Some(error.map_or(detail.clone(), |error| format!("{error}; {detail}")));
    }
    Ok((state, error))
}

fn test_candidate_with_scratch(
    candidate: &MutationCandidate,
    timeout: Duration,
    execution: &TestExecution,
    scratch: &mut Option<WorkerScratch>,
    warm: &WarmBuilds,
) -> Result<(MutationState, Option<String>), RunError> {
    if !execution.uses_cargo() && candidate.mutation.requires_compile_validation() {
        return Ok((
            MutationState::Skipped,
            Some("mutant needs Cargo type validation before a custom command".to_owned()),
        ));
    }
    let area = prepare_worker_scratch(scratch, &candidate.workspace, warm)?;
    let result = match &execution.command {
        TestCommand::Cargo => {
            area.write_mutant(candidate)?;
            let temporary = area.temporary.path().to_path_buf();
            let copied_workspace = area.copied_workspace.clone();
            run_mutant_cargo_tests(
                &temporary,
                &copied_workspace,
                &candidate.workspace,
                &candidate.test_selection,
                timeout,
                execution,
            )
        }
        TestCommand::Custom(command) => {
            let sources = area.write_custom_mutant(candidate)?;
            let copied_workspace = area.copied_workspace.clone();
            run_custom_command(
                command,
                &copied_workspace,
                &candidate.workspace,
                &sources,
                execution,
                timeout,
            )
        }
    };
    match area.reset_after_mutant() {
        Ok(()) => result,
        Err(reset) => match result {
            Ok(_) => Err(reset),
            Err(operation) => Err(run_error(format!("{operation}; {reset}"))),
        },
    }
}

fn prepare_worker_scratch<'a>(
    scratch: &'a mut Option<WorkerScratch>,
    workspace: &Workspace,
    warm: &WarmBuilds,
) -> Result<&'a mut WorkerScratch, RunError> {
    let needs_new = scratch
        .as_ref()
        .is_none_or(|area| area.workspace_root != workspace.root);
    if needs_new {
        *scratch = Some(match warm.claim(&workspace.root)? {
            Some(existing) => existing,
            None => WorkerScratch::create(workspace)?,
        });
    }
    Ok(scratch
        .as_mut()
        .expect("worker scratch must exist after create"))
}

fn add_mutation_area_to_error<T>(
    result: Result<T, RunError>,
    temporary_path: Option<&Path>,
) -> Result<T, RunError> {
    result.map_err(|error| match temporary_path {
        Some(path) => run_error(format!("{error}; {}", mutation_area_detail(path))),
        None => error,
    })
}

fn mutation_area_detail(path: &Path) -> String {
    format!("mutation area: {}", path.display())
}

fn test_cargo_mutant(
    candidate: &MutationCandidate,
    temporary: &Path,
    copied_workspace: &Path,
    timeout: Duration,
    execution: &TestExecution,
) -> Result<(MutationState, Option<String>), RunError> {
    write_mutant(&candidate.workspace, temporary, candidate)?;
    // One cargo test builds and runs the mutant. Classify compile failure as
    // skipped and test failure as killed from that single command's output.
    run_mutant_cargo_tests(
        temporary,
        copied_workspace,
        &candidate.workspace,
        &candidate.test_selection,
        timeout,
        execution,
    )
}

fn test_custom_mutant(
    candidate: &MutationCandidate,
    temporary: &Path,
    copied_workspace: &Path,
    command: &CustomCommand,
    execution: &TestExecution,
    timeout: Duration,
) -> Result<(MutationState, Option<String>), RunError> {
    if candidate.mutation.requires_compile_validation() {
        return Ok((
            MutationState::Skipped,
            Some("mutant needs Cargo type validation before a custom command".to_owned()),
        ));
    }
    let sources = write_custom_mutant(&candidate.workspace, temporary, candidate)?;
    run_custom_command(
        command,
        copied_workspace,
        &candidate.workspace,
        &sources,
        execution,
        timeout,
    )
}

fn run_mutant_cargo_tests(
    temporary: &Path,
    copied_workspace: &Path,
    workspace: &Workspace,
    selection: &CandidateTestSelection,
    timeout: Duration,
    execution: &TestExecution,
) -> Result<(MutationState, Option<String>), RunError> {
    let outcome = match selection {
        CandidateTestSelection::FullSuite => run_cargo_command(
            temporary,
            copied_workspace,
            workspace,
            timeout,
            execution,
            None,
        )?,
        CandidateTestSelection::Tests(tests) => run_selected_cargo_tests(
            temporary,
            copied_workspace,
            workspace,
            tests,
            timeout,
            execution,
        )?,
        CandidateTestSelection::NotCovered => {
            return Ok((MutationState::NotCovered, None));
        }
    };
    match outcome.outcome {
        CargoOutcome::Passed => Ok((MutationState::Escaped, None)),
        CargoOutcome::Failed(detail) if cargo_failure_is_compile(&detail) => Ok((
            MutationState::Skipped,
            Some(format!("mutant did not compile: {}", cargo_detail(detail))),
        )),
        CargoOutcome::Failed(_) => Ok((MutationState::Killed, None)),
        CargoOutcome::TimedOut => Ok((
            MutationState::Errored,
            Some(format!(
                "cargo test timed out after {} seconds",
                timeout.as_secs()
            )),
        )),
    }
}

/// True when Cargo failed while building the mutant rather than running tests.
fn cargo_failure_is_compile(detail: &str) -> bool {
    if detail.contains("could not compile") || detail.contains("Couldn't compile the test") {
        return true;
    }
    // A test binary that dies from a crash, such as a stack overflow or an
    // abort, never prints the libtest summary, but Cargo still reports the
    // failed run, so that output marks a run-time failure.
    if detail.contains("error: test failed") {
        return false;
    }
    detail.contains("error")
        && !detail.contains("test result:")
        && !detail.contains("FAILED")
        && !detail.contains("failures:")
}

fn run_selected_cargo_tests(
    temporary: &Path,
    copied_workspace: &Path,
    workspace: &Workspace,
    tests: &[TestIdentity],
    timeout: Duration,
    execution: &TestExecution,
) -> Result<CargoCommandOutcome, RunError> {
    for test in tests {
        let outcome = run_cargo_command(
            temporary,
            copied_workspace,
            workspace,
            timeout,
            execution,
            Some(test),
        )?;
        if !matches!(outcome.outcome, CargoOutcome::Passed) {
            return Ok(outcome);
        }
    }
    Ok(CargoCommandOutcome {
        outcome: CargoOutcome::Passed,
        duration: Duration::ZERO,
    })
}

fn write_mutant(
    workspace: &Workspace,
    temporary: &Path,
    candidate: &MutationCandidate,
) -> Result<(), RunError> {
    let path = copied_path(workspace, temporary, &candidate.source)?;
    let source = fs::read_to_string(&path)
        .map_err(|error| run_error(format!("could not read {}: {error}", path.display())))?;
    let mutant = apply_candidate_mutation(candidate, &source)?;
    fs::write(&path, mutant)
        .map_err(|error| run_error(format!("could not write {}: {error}", path.display())))
}

struct CustomMutationSources {
    original: PathBuf,
    changed: PathBuf,
}

fn write_custom_mutant(
    workspace: &Workspace,
    temporary: &Path,
    candidate: &MutationCandidate,
) -> Result<CustomMutationSources, RunError> {
    let changed = copied_path(workspace, temporary, &candidate.source)?;
    let source = fs::read_to_string(&changed)
        .map_err(|error| run_error(format!("could not read {}: {error}", changed.display())))?;
    let relative = changed.strip_prefix(temporary).map_err(|_| {
        run_error(format!(
            "could not prepare custom command source {}",
            changed.display()
        ))
    })?;
    let original = temporary.join("original-source").join(relative);
    let parent = original
        .parent()
        .expect("original source must have a parent");
    fs::create_dir_all(parent)
        .map_err(|error| run_error(format!("could not create {}: {error}", parent.display())))?;
    fs::write(&original, &source)
        .map_err(|error| run_error(format!("could not write {}: {error}", original.display())))?;
    let mutant = apply_candidate_mutation(candidate, &source)?;
    fs::write(&changed, mutant)
        .map_err(|error| run_error(format!("could not write {}: {error}", changed.display())))?;
    Ok(CustomMutationSources { original, changed })
}

fn apply_candidate_mutation(
    candidate: &MutationCandidate,
    source: &str,
) -> Result<String, RunError> {
    candidate.mutation.apply(source).ok_or_else(|| {
        run_error(format!(
            "could not apply mutation to {}",
            candidate.source.display()
        ))
    })
}

enum CargoOutcome {
    Passed,
    Failed(String),
    TimedOut,
}

struct CargoCommandOutcome {
    outcome: CargoOutcome,
    duration: Duration,
}

enum ProcessOutcome {
    Exited(std::process::ExitStatus),
    TimedOut,
}

struct ProcessChild {
    process: std::process::Child,
    active: bool,
}

impl ProcessChild {
    fn new(process: std::process::Child) -> Self {
        Self {
            process,
            active: true,
        }
    }

    fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>, RunError> {
        match self.process.try_wait() {
            Ok(Some(status)) => {
                self.active = false;
                Ok(Some(status))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                let operation = run_error(format!("could not wait for test command: {error}"));
                match self.stop_and_reap() {
                    Ok(()) => Err(operation),
                    Err(cleanup) => Err(run_error(format!("{operation}; {cleanup}"))),
                }
            }
        }
    }

    fn stop_and_reap(&mut self) -> Result<(), RunError> {
        let stop_error = stop_process(&mut self.process).err();
        if stop_error.is_some() {
            let _ = self.process.kill();
        }
        let wait = self
            .process
            .wait()
            .map_err(|error| run_error(format!("could not reap test command: {error}")));
        if wait.is_ok() {
            self.active = false;
        }
        match (stop_error, wait) {
            (None, Ok(_)) => Ok(()),
            (Some(stop), Ok(_)) => Err(stop),
            (None, Err(wait)) => Err(wait),
            (Some(stop), Err(wait)) => Err(run_error(format!("{stop}; {wait}"))),
        }
    }
}

impl Drop for ProcessChild {
    fn drop(&mut self) {
        if self.active {
            let _ = stop_process(&mut self.process);
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }
}

fn run_cargo_command(
    temporary: &Path,
    copied_workspace: &Path,
    workspace: &Workspace,
    timeout: Duration,
    execution: &TestExecution,
    test: Option<&TestIdentity>,
) -> Result<CargoCommandOutcome, RunError> {
    let manifest = copied_path(workspace, temporary, &workspace.manifest)?;
    let diagnostic_path = temporary.join("cargo-stderr");
    let diagnostics = create_scratch_file(temporary, &diagnostic_path).map_err(|error| {
        run_error(format!(
            "could not create Cargo diagnostic output {}: {error}",
            diagnostic_path.display()
        ))
    })?;
    let diagnostic_stdout = diagnostics.try_clone().map_err(|error| {
        run_error(format!(
            "could not prepare Cargo diagnostic output {}: {error}",
            diagnostic_path.display()
        ))
    })?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .args(["test", "--manifest-path"])
        .arg(manifest)
        .args(["--target-dir"])
        .arg(temporary.join("target"))
        .current_dir(copied_workspace)
        .env_remove("CARGO_TARGET_DIR")
        .stdout(Stdio::from(diagnostic_stdout))
        .stderr(Stdio::from(diagnostics));
    if let Some(jobs) = execution.build_jobs {
        command.arg("-j").arg(jobs.get().to_string());
    }
    if execution.cargo_profile == CargoTestProfile::SchemataFast {
        apply_fast_test_profile(&mut command);
    }
    if let Some(cargo_home) = &workspace.cargo_home {
        command.env("CARGO_HOME", copied_path(workspace, temporary, cargo_home)?);
    }
    configure_cargo_test_scope(&mut command, execution, test);
    stop_if_interrupted()?;
    configure_process_group(&mut command);
    let mut child = ProcessChild::new(
        command
            .spawn()
            .map_err(|error| run_error(format!("could not run cargo test: {error}")))?,
    );
    let started = Instant::now();
    let outcome = match wait_for_process(&mut child, timeout)? {
        ProcessOutcome::Exited(status) if status.success() => CargoOutcome::Passed,
        ProcessOutcome::Exited(_) => {
            CargoOutcome::Failed(fs::read_to_string(&diagnostic_path).unwrap_or_default())
        }
        ProcessOutcome::TimedOut => CargoOutcome::TimedOut,
    };
    Ok(CargoCommandOutcome {
        outcome,
        duration: started.elapsed(),
    })
}

fn configure_cargo_test_scope(
    command: &mut Command,
    execution: &TestExecution,
    test: Option<&TestIdentity>,
) {
    if execution.recursive && test.is_none() {
        command.arg("--workspace");
    }
    if let Some(test) = test {
        append_test_target(command, test);
    }
    command.args(&execution.cargo_flags);
    if let Some(test) = test {
        command.args(["--", "--exact", &test.name]);
    }
}

fn run_custom_command(
    command: &CustomCommand,
    copied_workspace: &Path,
    workspace: &Workspace,
    sources: &CustomMutationSources,
    execution: &TestExecution,
    timeout: Duration,
) -> Result<(MutationState, Option<String>), RunError> {
    let mut process = Command::new(&command.arguments[0]);
    process
        .args(&command.arguments[1..])
        .current_dir(copied_workspace)
        .env("MUTATE_ORIGINAL", &sources.original)
        .env("MUTATE_CHANGED", &sources.changed)
        .env("MUTATE_PACKAGE", &workspace.package_name)
        .env("MUTATE_TIMEOUT", timeout.as_secs().to_string())
        .env("TEST_RECURSIVE", execution.recursive.to_string())
        .env("MUTATE_VERBOSE", execution.verbose.to_string())
        .env("MUTATE_DEBUG", execution.debug.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    stop_if_interrupted()?;
    configure_process_group(&mut process);
    let mut child = ProcessChild::new(
        process
            .spawn()
            .map_err(|error| run_error(format!("could not run custom command: {error}")))?,
    );
    match wait_for_process(&mut child, timeout)? {
        ProcessOutcome::TimedOut => Ok((
            MutationState::Errored,
            Some(format!(
                "custom command timed out after {} seconds",
                timeout.as_secs()
            )),
        )),
        ProcessOutcome::Exited(status) => Ok(custom_command_result(status)),
    }
}

fn custom_command_result(status: std::process::ExitStatus) -> (MutationState, Option<String>) {
    match status.code() {
        Some(0) => (MutationState::Killed, None),
        Some(1) => (MutationState::Escaped, None),
        Some(2) => (MutationState::Skipped, None),
        Some(code) => (
            MutationState::Errored,
            Some(format!("custom command exited with status {code}")),
        ),
        None => (
            MutationState::Errored,
            Some("custom command stopped without an exit status".to_owned()),
        ),
    }
}

fn wait_for_process(
    child: &mut ProcessChild,
    timeout: Duration,
) -> Result<ProcessOutcome, RunError> {
    if let Some(status) = child.try_wait()? {
        return Ok(ProcessOutcome::Exited(status));
    }
    let deadline = Instant::now().checked_add(timeout);
    #[cfg(target_os = "linux")]
    if let Some(outcome) = wait_for_process_pidfd(child, deadline)? {
        return Ok(outcome);
    }
    #[cfg(target_os = "macos")]
    if let Some(outcome) = wait_for_process_kqueue(child, deadline)? {
        return Ok(outcome);
    }
    wait_for_process_poll(child, deadline)
}

fn wait_for_process_poll(
    child: &mut ProcessChild,
    deadline: Option<Instant>,
) -> Result<ProcessOutcome, RunError> {
    let mut interval = Duration::from_millis(1);
    let max_interval = Duration::from_millis(5);
    loop {
        if let Some(outcome) = check_wait_state(child, deadline)? {
            return Ok(outcome);
        }
        let sleep_for = wait_slice(deadline, interval);
        thread::sleep(sleep_for);
        interval = (interval * 2).min(max_interval);
    }
}

fn wait_slice(deadline: Option<Instant>, cap: Duration) -> Duration {
    match deadline {
        Some(limit) => limit.saturating_duration_since(Instant::now()).min(cap),
        None => cap,
    }
}

fn check_wait_state(
    child: &mut ProcessChild,
    deadline: Option<Instant>,
) -> Result<Option<ProcessOutcome>, RunError> {
    if let Some(status) = child.try_wait()? {
        return Ok(Some(ProcessOutcome::Exited(status)));
    }
    if mutation_run_was_interrupted() {
        child.stop_and_reap()?;
        return Err(run_error("mutation run interrupted"));
    }
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        child.stop_and_reap()?;
        return Ok(Some(ProcessOutcome::TimedOut));
    }
    Ok(None)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct OwnedRawFd(libc::c_int);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for OwnedRawFd {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.0);
        }
    }
}

#[cfg(target_os = "linux")]
fn wait_for_process_pidfd(
    child: &mut ProcessChild,
    deadline: Option<Instant>,
) -> Result<Option<ProcessOutcome>, RunError> {
    let Ok(pid) = libc::pid_t::try_from(child.process.id()) else {
        return Ok(None);
    };
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) as libc::c_int };
    if fd < 0 {
        return Ok(None);
    }
    let fd = OwnedRawFd(fd);
    let max_slice = Duration::from_millis(50);
    loop {
        if let Some(outcome) = check_wait_state(child, deadline)? {
            return Ok(Some(outcome));
        }
        let slice = wait_slice(deadline, max_slice);
        let timeout_ms = slice.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pollfd = libc::pollfd {
            fd: fd.0,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
        if ready < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Ok(None);
        }
    }
}

#[cfg(target_os = "macos")]
fn wait_for_process_kqueue(
    child: &mut ProcessChild,
    deadline: Option<Instant>,
) -> Result<Option<ProcessOutcome>, RunError> {
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return Ok(None);
    }
    let kq = OwnedRawFd(kq);
    let change = libc::kevent {
        ident: child.process.id() as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let registered =
        unsafe { libc::kevent(kq.0, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if registered < 0 {
        return Ok(None);
    }
    let max_slice = Duration::from_millis(50);
    loop {
        if let Some(outcome) = check_wait_state(child, deadline)? {
            return Ok(Some(outcome));
        }
        let slice = wait_slice(deadline, max_slice);
        let spec = libc::timespec {
            tv_sec: slice.as_secs() as libc::time_t,
            tv_nsec: slice.subsec_nanos() as libc::c_long,
        };
        let mut event = libc::kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let ready = unsafe { libc::kevent(kq.0, std::ptr::null(), 0, &mut event, 1, &spec) };
        if ready < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Ok(None);
        }
    }
}

fn cargo_detail(detail: String) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        "Cargo exited with a failure status".to_owned()
    } else {
        detail.to_owned()
    }
}

#[cfg(unix)]
fn configure_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_process_group(_command: &mut Command) {}

#[cfg(unix)]
fn stop_process(child: &mut std::process::Child) -> Result<(), RunError> {
    let process_group = i32::try_from(child.id())
        .map_err(|error| run_error(format!("could not identify cargo test: {error}")))?;
    let result = unsafe { libc::kill(-process_group, libc::SIGKILL) };
    if result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(run_error(format!(
            "could not stop cargo test: {}",
            std::io::Error::last_os_error()
        )))
    }
}

#[cfg(windows)]
fn stop_process(child: &mut std::process::Child) -> Result<(), RunError> {
    let identifier = child.id().to_string();
    let status = Command::new("taskkill")
        .args(["/PID", &identifier, "/T", "/F"])
        .status()
        .map_err(|error| run_error(format!("could not stop cargo test: {error}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(run_error("could not stop cargo test"))
    }
}

#[cfg(all(not(unix), not(windows)))]
fn stop_process(child: &mut std::process::Child) -> Result<(), RunError> {
    child
        .kill()
        .map_err(|error| run_error(format!("could not stop cargo test: {error}")))
}

fn copy_workspace(workspace: &Workspace, destination: &Path) -> Result<PathBuf, RunError> {
    for source in &workspace.copy_paths {
        if workspace.excluded_copy_roots.contains(source) {
            continue;
        }
        let copied = copied_path(workspace, destination, source)?;
        let parent = copied.parent().expect("copied path must have a parent");
        fs::create_dir_all(parent).map_err(|error| {
            run_error(format!("could not create {}: {error}", parent.display()))
        })?;
        if copied.exists() {
            copy_directory(workspace, source, &copied)?;
        } else {
            copy_entry(workspace, source, &copied)?;
        }
    }
    copy_cargo_configurations(workspace, destination)?;
    link_cargo_home_stores(workspace, destination)?;
    rewrite_cargo_configurations(workspace, destination)?;
    rewrite_cargo_manifests(workspace, destination)?;
    copied_path(workspace, destination, &workspace.root)
}

fn rewrite_cargo_manifests(workspace: &Workspace, destination: &Path) -> Result<(), RunError> {
    for original in &workspace.manifests {
        let manifest = copied_path(workspace, destination, original)?;
        let text = fs::read_to_string(&manifest).map_err(|error| {
            run_error(format!("could not read {}: {error}", manifest.display()))
        })?;
        let mut value = toml::from_str::<toml::Value>(&text).map_err(|error| {
            run_error(format!("could not read {}: {error}", manifest.display()))
        })?;
        rewrite_manifest_paths(&mut value, workspace, destination)?;
        fs::write(
            &manifest,
            toml::to_string(&value).expect("manifest value must serialize"),
        )
        .map_err(|error| run_error(format!("could not write {}: {error}", manifest.display())))?;
    }
    Ok(())
}

fn rewrite_manifest_paths(
    value: &mut toml::Value,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    rewrite_manifest_paths_in_section(value, workspace, destination, &[])
}

fn rewrite_manifest_paths_in_section(
    value: &mut toml::Value,
    workspace: &Workspace,
    destination: &Path,
    sections: &[String],
) -> Result<(), RunError> {
    match value {
        toml::Value::Table(table) => {
            for (name, value) in table.iter_mut() {
                if is_manifest_path_value(name, sections) {
                    rewrite_absolute_path(value, workspace, destination)?;
                }
                let mut nested_sections = sections.to_vec();
                nested_sections.push(name.to_owned());
                rewrite_manifest_paths_in_section(value, workspace, destination, &nested_sections)?;
            }
        }
        toml::Value::Array(values) => {
            for value in values {
                rewrite_manifest_paths_in_section(value, workspace, destination, sections)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn rewrite_absolute_path(
    value: &mut toml::Value,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    if let toml::Value::String(path) = value {
        if Path::new(path).is_absolute() {
            let original = Path::new(path);
            let original = fs::canonicalize(original).map_err(|error| {
                run_error(format!(
                    "could not resolve absolute Cargo path {}: {error}",
                    original.display()
                ))
            })?;
            if !workspace
                .copy_paths
                .iter()
                .any(|root| original.starts_with(root))
                && !workspace.configurations.contains(&original)
            {
                return Err(run_error(format!(
                    "could not isolate absolute Cargo path: {}",
                    original.display()
                )));
            }
            *path = copied_path(workspace, destination, &original)?
                .display()
                .to_string();
        }
    }
    Ok(())
}

fn copied_path(
    workspace: &Workspace,
    destination: &Path,
    source: &Path,
) -> Result<PathBuf, RunError> {
    let relative = source.strip_prefix(&workspace.layout_root).map_err(|_| {
        run_error(format!(
            "path is outside the isolated workspace layout: {}",
            source.display()
        ))
    })?;
    Ok(destination.join(relative))
}

fn copy_cargo_configurations(workspace: &Workspace, destination: &Path) -> Result<(), RunError> {
    for configuration in &workspace.configurations {
        let copied = copied_path(workspace, destination, configuration)?;
        let parent = copied
            .parent()
            .expect("Cargo configuration must have a parent");
        fs::create_dir_all(parent).map_err(|error| {
            run_error(format!("could not create {}: {error}", parent.display()))
        })?;
        fs::copy(configuration, &copied).map_err(|error| {
            run_error(format!(
                "could not copy Cargo configuration {}: {error}",
                configuration.display()
            ))
        })?;
    }
    Ok(())
}

fn link_cargo_home_stores(workspace: &Workspace, destination: &Path) -> Result<(), RunError> {
    let Some(cargo_home) = &workspace.cargo_home else {
        return Ok(());
    };
    let copied_home = copied_path(workspace, destination, cargo_home)?;
    fs::create_dir_all(&copied_home).map_err(|error| {
        run_error(format!(
            "could not create the isolated Cargo home {}: {error}",
            copied_home.display()
        ))
    })?;
    for name in ["registry", "git", "credentials.toml", ".package-cache"] {
        let source = cargo_home.join(name);
        let link = copied_home.join(name);
        if link.symlink_metadata().is_ok() {
            continue;
        }
        if name != ".package-cache" && !source.exists() {
            continue;
        }
        share_cargo_home_store(&source, &link)?;
    }
    Ok(())
}

fn share_cargo_home_store(source: &Path, link: &Path) -> Result<(), RunError> {
    let linked = create_symbolic_link(source, link);
    #[cfg(windows)]
    let linked = linked.or_else(|error| match error.kind() {
        io::ErrorKind::PermissionDenied => Ok(()),
        _ => Err(error),
    });
    linked.map_err(|error| {
        run_error(format!(
            "could not share the Cargo home store {}: {error}",
            source.display()
        ))
    })
}

fn rewrite_cargo_configurations(workspace: &Workspace, destination: &Path) -> Result<(), RunError> {
    for configuration in &workspace.configurations {
        let copied = copied_path(workspace, destination, configuration)?;
        let text = fs::read_to_string(&copied).map_err(|error| {
            run_error(format!(
                "could not read Cargo configuration {}: {error}",
                copied.display()
            ))
        })?;
        let mut value = toml::from_str::<toml::Value>(&text).map_err(|error| {
            run_error(format!(
                "could not parse Cargo configuration {}: {error}",
                copied.display()
            ))
        })?;
        rewrite_configuration_paths(&mut value, workspace, destination)?;
        fs::write(
            &copied,
            toml::to_string(&value).expect("Cargo configuration value must serialize"),
        )
        .map_err(|error| {
            run_error(format!(
                "could not write Cargo configuration {}: {error}",
                copied.display()
            ))
        })?;
    }
    Ok(())
}

fn rewrite_configuration_paths(
    value: &mut toml::Value,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    let Some(table) = value.as_table_mut() else {
        return Ok(());
    };
    rewrite_configuration_includes(table.get_mut("include"), workspace, destination)?;
    rewrite_configuration_values(table.get_mut("paths"), workspace, destination)?;
    if let Some(build) = table.get_mut("build").and_then(toml::Value::as_table_mut) {
        rewrite_configuration_values(build.get_mut("target"), workspace, destination)?;
    }
    if let Some(target) = table.get_mut("target").and_then(toml::Value::as_table_mut) {
        for (_, settings) in target.iter_mut() {
            if let Some(settings) = settings.as_table_mut() {
                rewrite_configuration_executable(
                    settings.get_mut("runner"),
                    workspace,
                    destination,
                )?;
                rewrite_configuration_executable(
                    settings.get_mut("linker"),
                    workspace,
                    destination,
                )?;
            }
        }
    }
    rewrite_configuration_table_paths(table.get_mut("patch"), workspace, destination)?;
    rewrite_configuration_table_paths(table.get_mut("replace"), workspace, destination)?;
    Ok(())
}

fn rewrite_configuration_table_paths(
    value: Option<&mut toml::Value>,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    let Some(table) = value.and_then(toml::Value::as_table_mut) else {
        return Ok(());
    };
    rewrite_configuration_values(table.get_mut("path"), workspace, destination)?;
    for (_, child) in table.iter_mut() {
        rewrite_configuration_table_paths(Some(child), workspace, destination)?;
    }
    Ok(())
}

fn rewrite_configuration_includes(
    value: Option<&mut toml::Value>,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    let Some(values) = value.and_then(toml::Value::as_array_mut) else {
        return Ok(());
    };
    for value in values {
        if value.is_str() {
            rewrite_configuration_include(value, false, workspace, destination)?;
        } else if let Some(table) = value.as_table_mut() {
            let optional = table
                .get("optional")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            if let Some(path) = table.get_mut("path") {
                rewrite_configuration_include(path, optional, workspace, destination)?;
            }
        }
    }
    Ok(())
}

fn rewrite_configuration_include(
    value: &mut toml::Value,
    optional: bool,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    let Some(path) = value.as_str() else {
        return Ok(());
    };
    let path = Path::new(path);
    if optional && path.is_absolute() && !path.exists() {
        *value = toml::Value::String(
            destination
                .join(".mutarust-missing-configuration-include")
                .display()
                .to_string(),
        );
        return Ok(());
    }
    rewrite_absolute_path(value, workspace, destination)
}

fn rewrite_configuration_executable(
    value: Option<&mut toml::Value>,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    let Some(value) = value else {
        return Ok(());
    };
    if let Some(command) = value.as_str() {
        let program_length = command.find(char::is_whitespace).unwrap_or(command.len());
        let (program, arguments) = command.split_at(program_length);
        let mut rewritten = toml::Value::String(program.to_owned());
        rewrite_absolute_path(&mut rewritten, workspace, destination)?;
        if let Some(program) = rewritten.as_str() {
            *value = toml::Value::String(format!("{program}{arguments}"));
        }
    } else if let Some(program) = value.as_array_mut().and_then(|values| values.first_mut()) {
        rewrite_absolute_path(program, workspace, destination)?;
    }
    Ok(())
}

fn rewrite_configuration_values(
    value: Option<&mut toml::Value>,
    workspace: &Workspace,
    destination: &Path,
) -> Result<(), RunError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_str() {
        rewrite_absolute_path(value, workspace, destination)?;
    } else if let Some(values) = value.as_array_mut() {
        for value in values {
            rewrite_absolute_path(value, workspace, destination)?;
        }
    }
    Ok(())
}

/// Rewrites absolute path prefixes after a warm clean-suite tree is cloned.
///
/// Clean-suite copies rewrite Cargo paths into the template temporary root.
/// A private worker clone must retarget those bytes to its own root so mutants
/// change the files Cargo actually builds and tests.
fn remap_path_prefix_in_tree(
    root: &Path,
    from_prefix: &Path,
    to_prefix: &Path,
) -> Result<(), RunError> {
    if from_prefix == to_prefix {
        return Ok(());
    }
    let from = path_remap_bytes(from_prefix);
    let to = path_remap_bytes(to_prefix);
    remap_path_prefix_in_entry(root, root, &from, &to, false)
}

fn path_remap_bytes(path: &Path) -> Vec<u8> {
    path_to_bytes(path)
}

#[cfg(unix)]
fn path_to_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_to_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

fn remap_path_prefix_in_entry(
    root: &Path,
    path: &Path,
    from: &[u8],
    to: &[u8],
    in_target: bool,
) -> Result<(), RunError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| run_error(format!("could not inspect {}: {error}", path.display())))?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    if metadata.is_dir() {
        return remap_directory_entries(root, path, from, to, in_target);
    }
    if !metadata.is_file() || (in_target && !should_remap_target_file(path)) {
        return Ok(());
    }
    remap_file_prefix(path, from, to)
}

fn remap_directory_entries(
    root: &Path,
    path: &Path,
    from: &[u8],
    to: &[u8],
    in_target: bool,
) -> Result<(), RunError> {
    let is_target =
        in_target || (path.parent() == Some(root) && path.file_name() == Some("target".as_ref()));
    if in_target && should_skip_target_remap_dir(path) {
        return Ok(());
    }
    for entry in fs::read_dir(path)
        .map_err(|error| run_error(format!("could not read {}: {error}", path.display())))?
    {
        stop_if_interrupted()?;
        let entry =
            entry.map_err(|error| run_error(format!("could not read workspace entry: {error}")))?;
        remap_path_prefix_in_entry(root, &entry.path(), from, to, is_target)?;
    }
    Ok(())
}

fn remap_file_prefix(path: &Path, from: &[u8], to: &[u8]) -> Result<(), RunError> {
    let data = fs::read(path)
        .map_err(|error| run_error(format!("could not read {}: {error}", path.display())))?;
    let Some(updated) = replace_bytes(&data, from, to) else {
        return Ok(());
    };
    fs::write(path, updated)
        .map_err(|error| run_error(format!("could not write {}: {error}", path.display())))
}

fn should_skip_target_remap_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "incremental")
}

fn should_remap_target_file(path: &Path) -> bool {
    if path.extension().and_then(|ext| ext.to_str()) == Some("d") {
        return true;
    }
    path.ancestors().any(|ancestor| {
        ancestor
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == ".fingerprint" || name == "build")
    })
}

fn replace_bytes(input: &[u8], from: &[u8], to: &[u8]) -> Option<Vec<u8>> {
    let &first = from.first()?;
    let mut index = find_subslice(input, first, from)?;
    let mut output = Vec::with_capacity(input.len());
    let mut cursor = 0;
    loop {
        output.extend_from_slice(&input[cursor..index]);
        output.extend_from_slice(to);
        cursor = index + from.len();
        let Some(next) = find_subslice(&input[cursor..], first, from) else {
            output.extend_from_slice(&input[cursor..]);
            return Some(output);
        };
        index = cursor + next;
    }
}

fn find_subslice(haystack: &[u8], first: u8, needle: &[u8]) -> Option<usize> {
    if haystack.len() < needle.len() {
        return None;
    }
    let last_start = haystack.len() - needle.len();
    let mut offset = 0;
    while offset <= last_start {
        let rel = haystack[offset..=last_start]
            .iter()
            .position(|&byte| byte == first)?;
        let candidate = offset + rel;
        if haystack[candidate..candidate + needle.len()] == *needle {
            return Some(candidate);
        }
        offset = candidate + 1;
    }
    None
}

fn clone_tree_with_shared_dependencies(
    source: &Path,
    destination: &Path,
    crate_prefixes: &[String],
) -> Result<(), RunError> {
    for entry in fs::read_dir(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?
    {
        stop_if_interrupted()?;
        let entry =
            entry.map_err(|error| run_error(format!("could not read workspace entry: {error}")))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let file_type = fs::symlink_metadata(&from)
            .map_err(|error| run_error(format!("could not inspect {}: {error}", from.display())))?
            .file_type();
        if !is_copyable_file_type(&file_type) {
            continue;
        }
        if file_type.is_symlink() {
            copy_symbolic_link(&from, &to)?;
            continue;
        }
        if file_type.is_dir() {
            fs::create_dir(&to).map_err(|error| {
                run_error(format!("could not create {}: {error}", to.display()))
            })?;
            if entry.file_name() == "target" {
                clone_target_directory(&from, &to, crate_prefixes)?;
            } else {
                clone_tree_with_shared_dependencies(&from, &to, crate_prefixes)?;
            }
            continue;
        }
        if file_type.is_file() {
            fs::copy(&from, &to).map_err(|error| {
                run_error(format!(
                    "could not copy {} to {}: {error}",
                    from.display(),
                    to.display()
                ))
            })?;
            continue;
        }
    }
    Ok(())
}

fn clone_target_directory(
    source: &Path,
    destination: &Path,
    crate_prefixes: &[String],
) -> Result<(), RunError> {
    for entry in fs::read_dir(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?
    {
        stop_if_interrupted()?;
        let entry =
            entry.map_err(|error| run_error(format!("could not read target entry: {error}")))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let file_type = fs::symlink_metadata(&from)
            .map_err(|error| run_error(format!("could not inspect {}: {error}", from.display())))?
            .file_type();
        if file_type.is_dir() {
            fs::create_dir(&to).map_err(|error| {
                run_error(format!("could not create {}: {error}", to.display()))
            })?;
            clone_target_profile(&from, &to, crate_prefixes)?;
            continue;
        }
        if file_type.is_file() || file_type.is_symlink() {
            if entry.file_name() == ".cargo-lock" {
                fs::copy(&from, &to).map_err(|error| {
                    run_error(format!(
                        "could not copy {} to {}: {error}",
                        from.display(),
                        to.display()
                    ))
                })?;
            } else {
                link_or_copy(&from, &to)?;
            }
        }
    }
    Ok(())
}

fn clone_target_profile(
    source: &Path,
    destination: &Path,
    crate_prefixes: &[String],
) -> Result<(), RunError> {
    for entry in fs::read_dir(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?
    {
        stop_if_interrupted()?;
        let entry = entry
            .map_err(|error| run_error(format!("could not read target profile entry: {error}")))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let file_type = fs::symlink_metadata(&from)
            .map_err(|error| run_error(format!("could not inspect {}: {error}", from.display())))?
            .file_type();

        if file_type.is_dir() {
            clone_profile_subdirectory(&from, &to, &name, crate_prefixes)?;
            continue;
        }
        if name == ".cargo-lock" || is_crate_target_entry(&name, crate_prefixes) {
            fs::copy(&from, &to).map_err(|error| {
                run_error(format!(
                    "could not copy {} to {}: {error}",
                    from.display(),
                    to.display()
                ))
            })?;
        } else {
            link_or_copy(&from, &to)?;
        }
    }
    Ok(())
}

fn clone_profile_subdirectory(
    from: &Path,
    to: &Path,
    name: &str,
    crate_prefixes: &[String],
) -> Result<(), RunError> {
    match name {
        "deps" => {
            fs::create_dir(to).map_err(|error| {
                run_error(format!("could not create {}: {error}", to.display()))
            })?;
            clone_deps_directory(from, to, crate_prefixes)
        }
        ".fingerprint" | "build" | "incremental" => {
            fs::create_dir(to).map_err(|error| {
                run_error(format!("could not create {}: {error}", to.display()))
            })?;
            clone_named_subdirectories(from, to, crate_prefixes)
        }
        _ => {
            if is_crate_target_entry(name, crate_prefixes) {
                fs::create_dir(to).map_err(|error| {
                    run_error(format!("could not create {}: {error}", to.display()))
                })?;
                copy_tree(from, to)
            } else {
                link_or_copy(from, to)
            }
        }
    }
}

fn clone_deps_directory(
    source: &Path,
    destination: &Path,
    crate_prefixes: &[String],
) -> Result<(), RunError> {
    for entry in fs::read_dir(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?
    {
        stop_if_interrupted()?;
        let entry =
            entry.map_err(|error| run_error(format!("could not read deps entry: {error}")))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".cargo-lock" || is_crate_target_entry(&name, crate_prefixes) {
            fs::copy(&from, &to).map_err(|error| {
                run_error(format!(
                    "could not copy {} to {}: {error}",
                    from.display(),
                    to.display()
                ))
            })?;
        } else {
            link_or_copy(&from, &to)?;
        }
    }
    Ok(())
}

fn clone_named_subdirectories(
    source: &Path,
    destination: &Path,
    crate_prefixes: &[String],
) -> Result<(), RunError> {
    for entry in fs::read_dir(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?
    {
        stop_if_interrupted()?;
        let entry = entry.map_err(|error| run_error(format!("could not read entry: {error}")))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_crate_target_entry(&name, crate_prefixes) {
            fs::create_dir(&to).map_err(|error| {
                run_error(format!("could not create {}: {error}", to.display()))
            })?;
            copy_tree(&from, &to)?;
        } else {
            link_or_copy(&from, &to)?;
        }
    }
    Ok(())
}

fn link_or_copy(from: &Path, to: &Path) -> Result<(), RunError> {
    if create_symbolic_link(from, to).is_ok() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(from)
        .map_err(|error| run_error(format!("could not inspect {}: {error}", from.display())))?;
    if metadata.is_dir() {
        if !to.exists() {
            fs::create_dir(to).map_err(|error| {
                run_error(format!("could not create {}: {error}", to.display()))
            })?;
        }
        copy_tree(from, to)
    } else {
        fs::copy(from, to)
            .map(|_| ())
            .map_err(|error| run_error(format!("could not copy {}: {error}", from.display())))
    }
}

fn is_crate_target_entry(name: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|prefix| {
        if let Some(rest) = name.strip_prefix(prefix) {
            rest.is_empty()
                || rest.starts_with('-')
                || rest.starts_with('.')
                || rest.starts_with('_')
        } else {
            false
        }
    })
}

/// Copies every file and directory under `source` into an existing `destination`.
///
/// Used to seed a private worker scratch from a warm clean-suite template,
/// including the Cargo target directory.
fn copy_tree(source: &Path, destination: &Path) -> Result<(), RunError> {
    for entry in fs::read_dir(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?
    {
        stop_if_interrupted()?;
        let entry =
            entry.map_err(|error| run_error(format!("could not read workspace entry: {error}")))?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let file_type = fs::symlink_metadata(&from)
            .map_err(|error| run_error(format!("could not inspect {}: {error}", from.display())))?
            .file_type();
        if !is_copyable_file_type(&file_type) {
            continue;
        }
        if file_type.is_symlink() {
            copy_symbolic_link(&from, &to)?;
            continue;
        }
        if file_type.is_dir() {
            fs::create_dir(&to).map_err(|error| {
                run_error(format!("could not create {}: {error}", to.display()))
            })?;
            copy_tree(&from, &to)?;
            continue;
        }
        if file_type.is_file() {
            fs::copy(&from, &to).map_err(|error| {
                run_error(format!(
                    "could not copy {} to {}: {error}",
                    from.display(),
                    to.display()
                ))
            })?;
            continue;
        }
    }
    Ok(())
}

fn copy_directory(
    workspace: &Workspace,
    source: &Path,
    destination: &Path,
) -> Result<(), RunError> {
    for entry in fs::read_dir(source)
        .map_err(|error| run_error(format!("could not read {}: {error}", source.display())))?
    {
        stop_if_interrupted()?;
        let entry =
            entry.map_err(|error| run_error(format!("could not read workspace entry: {error}")))?;
        let source = entry.path();
        if workspace.excluded_copy_roots.contains(&source) {
            continue;
        }
        copy_entry(workspace, &source, &destination.join(entry.file_name()))?;
    }
    Ok(())
}

fn copy_entry(workspace: &Workspace, source: &Path, destination: &Path) -> Result<(), RunError> {
    let file_type = fs::symlink_metadata(source)
        .map_err(|error| run_error(format!("could not inspect {}: {error}", source.display())))?
        .file_type();
    if !is_copyable_file_type(&file_type) {
        return Ok(());
    }
    if file_type.is_symlink() {
        return copy_symbolic_link(source, destination);
    }
    if file_type.is_dir() {
        fs::create_dir(destination).map_err(|error| {
            run_error(format!(
                "could not create {}: {error}",
                destination.display()
            ))
        })?;
        copy_directory(workspace, source, destination)
    } else {
        fs::copy(source, destination)
            .map(|_| ())
            .map_err(|error| run_error(format!("could not copy {}: {error}", source.display())))
    }
}

fn is_copyable_file_type(file_type: &fs::FileType) -> bool {
    file_type.is_dir() || file_type.is_file() || file_type.is_symlink()
}

fn copy_symbolic_link(source: &Path, destination: &Path) -> Result<(), RunError> {
    let target = fs::read_link(source).map_err(|error| {
        run_error(format!(
            "could not read symbolic link {}: {error}",
            source.display()
        ))
    })?;
    create_symbolic_link(&target, destination).map_err(|error| {
        run_error(format!(
            "could not copy symbolic link {}: {error}",
            source.display()
        ))
    })
}

#[cfg(unix)]
fn create_symbolic_link(target: &Path, destination: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, destination)
}

#[cfg(windows)]
fn create_symbolic_link(target: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let absolute = if target.is_absolute() {
        target.to_path_buf()
    } else {
        destination
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(target)
    };
    if absolute.is_dir() {
        symlink_dir(target, destination)
    } else {
        symlink_file(target, destination)
    }
}

#[cfg(not(any(unix, windows)))]
fn create_symbolic_link(_target: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symbolic links are not supported on this platform",
    ))
}

/// Warm clean-suite workspace copies that mutation workers can claim.
///
/// A single sequential worker takes the original clean build. Parallel workers
/// each receive a private clone so no two workers share a writable target dir.
#[derive(Default)]
struct WarmBuilds {
    by_workspace: Mutex<BTreeMap<PathBuf, WorkerScratch>>,
    clone_for_each_worker: Mutex<bool>,
}

impl WarmBuilds {
    fn insert(&self, scratch: WorkerScratch) -> Result<(), RunError> {
        let mut builds = self
            .by_workspace
            .lock()
            .map_err(|_| run_error("could not store clean suite build after a previous panic"))?;
        builds
            .entry(scratch.workspace_root.clone())
            .or_insert(scratch);
        Ok(())
    }

    fn seed_each_worker(&self) -> Result<(), RunError> {
        let mut clone = self.clone_for_each_worker.lock().map_err(|_| {
            run_error("could not configure clean suite build sharing after a previous panic")
        })?;
        *clone = true;
        Ok(())
    }

    fn claim(&self, workspace_root: &Path) -> Result<Option<WorkerScratch>, RunError> {
        let clone = *self.clone_for_each_worker.lock().map_err(|_| {
            run_error("could not read clean suite build sharing after a previous panic")
        })?;
        if clone {
            self.clone_from(workspace_root)
        } else {
            Ok(self.take(workspace_root))
        }
    }

    fn take(&self, workspace_root: &Path) -> Option<WorkerScratch> {
        self.by_workspace
            .lock()
            .ok()
            .and_then(|mut builds| builds.remove(workspace_root))
    }

    fn clone_from(&self, workspace_root: &Path) -> Result<Option<WorkerScratch>, RunError> {
        let template = {
            let builds = self.by_workspace.lock().map_err(|_| {
                run_error("could not read clean suite build after a previous panic")
            })?;
            let Some(template) = builds.get(workspace_root) else {
                return Ok(None);
            };
            (
                template.temporary.path().to_path_buf(),
                template.workspace_root.clone(),
                template.layout_root.clone(),
                template
                    .copied_workspace
                    .strip_prefix(template.temporary.path())
                    .map_err(|_| run_error("clean suite workspace path left the temporary root"))?
                    .to_path_buf(),
                template.crate_prefixes.clone(),
            )
        };
        Ok(Some(WorkerScratch::clone_from_template(
            &template.0,
            template.1,
            template.2,
            &template.3,
            &template.4,
        )?))
    }
}

struct CleanSuite {
    duration: Duration,
    warm: WarmBuilds,
}

/// A long-lived copy of one Cargo workspace for one mutation worker.
///
/// The worker reuses the copy and its Cargo target directory across mutants so
/// later mutants rebuild only the changed crate. Workers claim a clean-suite
/// build (original or private clone) instead of starting from a cold target.
struct WorkerScratch {
    temporary: TemporaryWorkspace,
    workspace_root: PathBuf,
    layout_root: PathBuf,
    copied_workspace: PathBuf,
    dirty: Option<DirtySource>,
    crate_prefixes: Vec<String>,
    snapshot: WorkspaceSnapshot,
}

struct DirtySource {
    path: PathBuf,
    relative: PathBuf,
    original: String,
    original_copy: Option<PathBuf>,
}

const SCRATCH_SKIP_TOP: &[&str] = &[
    "target",
    "original-source",
    "cargo-stderr",
    "cargo-messages",
];

fn capture_scratch_snapshot(root: &Path) -> Result<WorkspaceSnapshot, RunError> {
    WorkspaceSnapshot::capture(root, SCRATCH_SKIP_TOP).map_err(run_error)
}

impl WorkerScratch {
    fn create(workspace: &Workspace) -> Result<Self, RunError> {
        let temporary = TemporaryWorkspace::create()?;
        let copied_workspace = copy_workspace(workspace, temporary.path())?;
        let snapshot = capture_scratch_snapshot(temporary.path())?;
        Ok(Self {
            temporary,
            workspace_root: workspace.root.clone(),
            layout_root: workspace.layout_root.clone(),
            copied_workspace,
            dirty: None,
            crate_prefixes: workspace.crate_prefixes.clone(),
            snapshot,
        })
    }

    fn clone_from_template(
        template_root: &Path,
        workspace_root: PathBuf,
        layout_root: PathBuf,
        workspace_relative: &Path,
        crate_prefixes: &[String],
    ) -> Result<Self, RunError> {
        let temporary = TemporaryWorkspace::create()?;
        clone_tree_with_shared_dependencies(template_root, temporary.path(), crate_prefixes)?;
        // Manifests, Cargo config, and target fingerprints embed absolute paths
        // from the clean-suite template. Point them at this private copy.
        remap_path_prefix_in_tree(temporary.path(), template_root, temporary.path())?;
        let snapshot = capture_scratch_snapshot(temporary.path())?;
        let copied_workspace = temporary.path().join(workspace_relative);
        Ok(Self {
            temporary,
            workspace_root,
            layout_root,
            copied_workspace,
            dirty: None,
            crate_prefixes: crate_prefixes.to_vec(),
            snapshot,
        })
    }

    fn reset_after_mutant(&mut self) -> Result<(), RunError> {
        let skip = self.dirty.as_ref().map(|dirty| dirty.relative.as_path());
        self.snapshot.restore(skip).map(|_| ()).map_err(run_error)
    }

    fn restore_dirty(&mut self) -> Result<(), RunError> {
        if self.dirty.take().is_none() {
            return Ok(());
        }
        self.snapshot.restore(None).map(|_| ()).map_err(run_error)
    }

    fn ensure_dirty_for(
        &mut self,
        workspace: &Workspace,
        source: &Path,
    ) -> Result<&mut DirtySource, RunError> {
        let path = copied_path(workspace, self.temporary.path(), source)?;
        let reuse = self.dirty.as_ref().is_some_and(|dirty| dirty.path == path);
        if !reuse {
            self.restore_dirty()?;
            let relative = path
                .strip_prefix(self.temporary.path())
                .map_err(|_| {
                    run_error(format!(
                        "could not prepare scratch source {}",
                        path.display()
                    ))
                })?
                .to_path_buf();
            let original = fs::read_to_string(&path).map_err(|error| {
                run_error(format!("could not read {}: {error}", path.display()))
            })?;
            self.dirty = Some(DirtySource {
                path,
                relative,
                original,
                original_copy: None,
            });
        }
        Ok(self.dirty.as_mut().expect("dirty source must be populated"))
    }

    fn write_mutant(&mut self, candidate: &MutationCandidate) -> Result<(), RunError> {
        let temporary = self.temporary.path().to_path_buf();
        let dirty = self.ensure_dirty_for(&candidate.workspace, &candidate.source)?;
        let mutant = apply_candidate_mutation(candidate, &dirty.original)?;
        write_scratch_file(&temporary, &dirty.path, mutant.as_bytes()).map_err(|error| {
            run_error(format!("could not write {}: {error}", dirty.path.display()))
        })
    }

    fn write_custom_mutant(
        &mut self,
        candidate: &MutationCandidate,
    ) -> Result<CustomMutationSources, RunError> {
        let temporary = self.temporary.path().to_path_buf();
        let dirty = self.ensure_dirty_for(&candidate.workspace, &candidate.source)?;
        let original = match &dirty.original_copy {
            Some(existing) => existing.clone(),
            None => {
                let copy = temporary.join("original-source").join(&dirty.relative);
                dirty.original_copy = Some(copy.clone());
                copy
            }
        };
        write_scratch_file(&temporary, &original, dirty.original.as_bytes()).map_err(|error| {
            run_error(format!("could not write {}: {error}", original.display()))
        })?;
        let mutant = apply_candidate_mutation(candidate, &dirty.original)?;
        let changed = dirty.path.clone();
        write_scratch_file(&temporary, &changed, mutant.as_bytes()).map_err(|error| {
            run_error(format!("could not write {}: {error}", changed.display()))
        })?;
        Ok(CustomMutationSources { original, changed })
    }
}

struct MutationPlan {
    workspaces: Vec<Arc<Workspace>>,
    candidates: Vec<MutationCandidate>,
}

struct IndexedCandidate {
    index: usize,
    candidate: MutationCandidate,
}

struct IndexedResult {
    index: usize,
    result: MutationResult,
}

struct MutationCandidate {
    workspace: Arc<Workspace>,
    source: PathBuf,
    mutator: String,
    mutation: Mutation,
    evidence: MutationEvidence,
    test_selection: CandidateTestSelection,
}

#[derive(Eq, PartialEq)]
enum CandidateTestSelection {
    NotCovered,
    FullSuite,
    Tests(Vec<TestIdentity>),
}

struct Workspace {
    root: PathBuf,
    source_root: PathBuf,
    manifest: PathBuf,
    package_name: String,
    layout_root: PathBuf,
    copy_paths: Vec<PathBuf>,
    configurations: Vec<PathBuf>,
    cargo_home: Option<PathBuf>,
    excluded_copy_roots: Vec<PathBuf>,
    manifests: Vec<PathBuf>,
    crate_prefixes: Vec<String>,
}

struct TemporaryWorkspace {
    path: Option<PathBuf>,
    #[cfg(unix)]
    root_id: Option<(u64, u64)>,
}

impl TemporaryWorkspace {
    fn create() -> Result<Self, RunError> {
        for _ in 0..100 {
            let path = temporary_workspace_path();
            match create_private_directory(&path) {
                Ok(()) => {
                    #[cfg(unix)]
                    let root_id = {
                        use std::os::unix::fs::MetadataExt;
                        match fs::symlink_metadata(&path) {
                            Ok(meta) => Some((meta.dev(), meta.ino())),
                            Err(error) => {
                                let _ = fs::remove_dir(&path);
                                return Err(run_error(format!(
                                    "could not inspect temporary workspace {}: {error}",
                                    path.display()
                                )));
                            }
                        }
                    };
                    return Ok(Self {
                        path: Some(path),
                        #[cfg(unix)]
                        root_id,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(run_error(format!(
                        "could not create temporary workspace {}: {error}",
                        path.display()
                    )));
                }
            }
        }
        Err(run_error("could not create a unique temporary workspace"))
    }

    fn take(&mut self) -> Self {
        Self {
            path: self.path.take(),
            #[cfg(unix)]
            root_id: self.root_id.take(),
        }
    }

    fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("temporary workspace path must exist before cleanup")
    }

    fn finish<T>(mut self, result: Result<T, RunError>, keep: bool) -> Result<T, RunError> {
        if keep {
            self.path.take();
            return result;
        }
        let path = self.path().to_path_buf();
        #[cfg(unix)]
        let root_id = self.root_id;
        #[cfg(not(unix))]
        let root_id: Option<(u64, u64)> = None;
        match remove_temporary_directory(&path, root_id) {
            Ok(()) => {
                self.path.take();
                result
            }
            Err(error) => {
                let cleanup = format!(
                    "could not remove temporary workspace {}: {error}",
                    path.display()
                );
                match result {
                    Ok(_) => Err(run_error(cleanup)),
                    Err(operation) => Err(run_error(format!("{operation}; {cleanup}"))),
                }
            }
        }
    }
}

impl Drop for TemporaryWorkspace {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            #[cfg(unix)]
            let root_id = self.root_id;
            #[cfg(not(unix))]
            let root_id: Option<(u64, u64)> = None;
            let _ = remove_temporary_directory(path, root_id);
        }
    }
}

fn remove_temporary_directory(path: &Path, expected_id: Option<(u64, u64)>) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "temporary workspace root is no longer a real directory",
        ));
    }
    #[cfg(unix)]
    if let Some(expected) = expected_id {
        use std::os::unix::fs::MetadataExt;
        if (metadata.dev(), metadata.ino()) != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "temporary workspace root identity changed",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = expected_id;
    fs::remove_dir_all(path)
}

fn temporary_workspace_path() -> PathBuf {
    let id = NEXT_TEMPORARY_WORKSPACE.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!("mutarust-{}-{id}", std::process::id()))
}

#[cfg(unix)]
fn create_private_directory(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_directory(path: &Path) -> std::io::Result<()> {
    fs::create_dir(path)
}

fn run_error(message: impl Into<String>) -> RunError {
    RunError {
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::{
        DisplayFilter, MutationResult, MutationRun, MutationState, adaptive_timeout,
        cargo_build_jobs, cargo_failure_is_compile,
    };

    #[test]
    fn artifact_prefixes_include_only_selected_manifests_and_the_fallback() {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let fixture = Fixture(
            fs::canonicalize(std::env::temp_dir())
                .unwrap()
                .join(format!(
                    "mutarust-prefixes-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                )),
        );
        fs::create_dir_all(fixture.0.join("first/src")).unwrap();
        fs::create_dir_all(fixture.0.join("second/src")).unwrap();
        fs::write(
            fixture.0.join("Cargo.toml"),
            "[workspace]\nmembers = [\"first\", \"second\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        fs::write(
            fixture.0.join("first/Cargo.toml"),
            "[package]\nname = \"first-package\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nname = \"custom_lib\"\n[[bin]]\nname = \"tool-bin\"\npath = \"src/main.rs\"\n",
        )
        .unwrap();
        fs::write(fixture.0.join("first/src/lib.rs"), "").unwrap();
        fs::write(fixture.0.join("first/src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(
            fixture.0.join("second/Cargo.toml"),
            "[package]\nname = \"second-package\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(fixture.0.join("second/src/lib.rs"), "").unwrap();
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(fixture.0.join("Cargo.toml"))
            .no_deps()
            .exec()
            .unwrap();
        let manifest = fixture.0.join("first/Cargo.toml");
        let package = super::CargoPackage {
            manifest: manifest.clone(),
            name: "fallback-package".to_owned(),
        };
        let prefixes =
            super::target_artifact_prefixes(&metadata, &[manifest.clone(), manifest], &package);
        assert_eq!(
            prefixes,
            [
                "custom_lib",
                "fallback-package",
                "fallback_package",
                "first-package",
                "first_package",
                "libcustom_lib",
                "libfallback-package",
                "libfallback_package",
                "libfirst-package",
                "libfirst_package",
                "libtool-bin",
                "libtool_bin",
                "tool-bin",
                "tool_bin",
            ]
        );
        assert_eq!(
            super::target_artifact_prefixes(&metadata, &[], &package),
            [
                "fallback-package",
                "fallback_package",
                "libfallback-package",
                "libfallback_package"
            ]
        );
    }

    #[test]
    fn cargo_build_jobs_divides_cpus_across_workers() {
        let cpus = cargo_build_jobs(1);
        assert!(cpus >= 1);
        assert_eq!(cargo_build_jobs(cpus), 1);
        assert_eq!(cargo_build_jobs(usize::MAX), 1);
        if cpus >= 2 {
            assert_eq!(cargo_build_jobs(2), cpus / 2);
        }
    }

    #[test]
    fn display_filter_honours_silent_quiet_and_every_status_letter() {
        let silent = DisplayFilter {
            silent: true,
            quiet: true,
            output_statuses: Some("kesnx".to_owned()),
        };
        for state in [
            MutationState::Killed,
            MutationState::Escaped,
            MutationState::Skipped,
            MutationState::NotCovered,
            MutationState::Errored,
        ] {
            assert!(!silent.shows(state), "silent hides {state:?}");
        }

        let quiet = DisplayFilter {
            quiet: true,
            ..DisplayFilter::default()
        };
        assert!(quiet.shows(MutationState::Escaped));
        assert!(!quiet.shows(MutationState::Killed));

        let letters = DisplayFilter {
            output_statuses: Some("ksnx".to_owned()),
            quiet: true,
            ..DisplayFilter::default()
        };
        assert!(letters.shows(MutationState::Killed));
        assert!(letters.shows(MutationState::Skipped));
        assert!(letters.shows(MutationState::NotCovered));
        assert!(letters.shows(MutationState::Errored));
        assert!(
            !letters.shows(MutationState::Escaped),
            "output_statuses overrides quiet and can hide escaped"
        );
    }

    #[test]
    fn mutation_score_uses_the_parity_states() {
        let run = MutationRun {
            results: [
                MutationState::Killed,
                MutationState::Escaped,
                MutationState::Errored,
                MutationState::NotCovered,
                MutationState::Skipped,
            ]
            .into_iter()
            .map(test_result)
            .collect(),
            has_coverage: true,
        };

        assert_eq!(run.mutation_score(), 3.0 / 5.0);
        assert_eq!(run.covered_mutation_score(), 3.0 / 4.0);
        let summaries = run.mutator_summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].killed, 2);
        assert_eq!(summaries[0].escaped, 1);
        assert_eq!(summaries[0].skipped, 1);
        assert_eq!(summaries[0].total, 4);
    }

    #[test]
    fn covered_score_is_zero_without_a_coverage_map() {
        let run = MutationRun {
            results: vec![test_result(MutationState::Killed)],
            has_coverage: false,
        };

        assert_eq!(run.covered_mutation_score(), 0.0);
    }

    #[test]
    fn adaptive_timeout_has_a_duration_limit() {
        assert_eq!(
            adaptive_timeout(Duration::ZERO, Some(f64::MAX), Duration::from_secs(1),),
            Duration::from_secs(u64::MAX)
        );
    }

    #[test]
    fn wait_for_process_detects_exit_status() {
        #[cfg(windows)]
        let mut command = {
            let mut cmd = std::process::Command::new("cmd");
            cmd.args(["/C", "exit 0"]);
            cmd
        };
        #[cfg(not(windows))]
        let mut command = std::process::Command::new("true");
        let mut child = super::ProcessChild::new(command.spawn().expect("command must spawn"));
        let outcome = super::wait_for_process(&mut child, Duration::from_secs(5))
            .expect("wait_for_process must succeed");
        assert!(matches!(
            outcome,
            super::ProcessOutcome::Exited(status) if status.success()
        ));
    }

    #[test]
    fn is_crate_target_entry_distinguishes_crate_and_dependency_artifacts() {
        let prefixes = vec![
            "mutarust".to_string(),
            "libmutarust".to_string(),
            "install_smoke".to_string(),
        ];
        assert!(super::is_crate_target_entry(
            "mutarust-c78832d192c04bb5",
            &prefixes
        ));
        assert!(super::is_crate_target_entry(
            "libmutarust-c78832d192c04bb5.rlib",
            &prefixes
        ));
        assert!(super::is_crate_target_entry(
            "mutarust-c78832d192c04bb5.d",
            &prefixes
        ));
        assert!(super::is_crate_target_entry(
            "install_smoke-328d3868fd379d88",
            &prefixes
        ));
        assert!(!super::is_crate_target_entry("syn-2.0.119", &prefixes));
        assert!(!super::is_crate_target_entry(
            "libserde-1.0.229.rlib",
            &prefixes
        ));
        assert!(!super::is_crate_target_entry("quote-1.0.47", &prefixes));
    }

    #[test]
    fn clone_target_profile_symlinks_dependencies_and_copies_crate_artifacts() {
        let template =
            super::TemporaryWorkspace::create().expect("template workspace must be created");
        let target_debug = template.path().join("target").join("debug");
        let deps = target_debug.join("deps");
        let fingerprint = target_debug.join(".fingerprint");
        fs::create_dir_all(&deps).expect("deps dir must exist");
        fs::create_dir_all(&fingerprint).expect("fingerprint dir must exist");

        fs::write(deps.join("libsyn-123.rlib"), b"syn-data").expect("write syn");
        fs::write(deps.join("libmutarust-456.rlib"), b"mutarust-data").expect("write mutarust");
        fs::write(target_debug.join(".cargo-lock"), b"").expect("write lock");
        fs::create_dir(fingerprint.join("syn-123")).expect("syn fingerprint dir");
        fs::create_dir(fingerprint.join("mutarust-456")).expect("mutarust fingerprint dir");

        let dest =
            super::TemporaryWorkspace::create().expect("destination workspace must be created");
        let dest_debug = dest.path().join("target").join("debug");
        fs::create_dir_all(&dest_debug).expect("dest debug dir must exist");

        let prefixes = vec!["mutarust".to_string(), "libmutarust".to_string()];
        super::clone_target_profile(&target_debug, &dest_debug, &prefixes)
            .expect("clone profile must succeed");

        let lock_meta =
            fs::symlink_metadata(dest_debug.join(".cargo-lock")).expect("cargo lock metadata");
        assert!(lock_meta.file_type().is_file());
        assert!(!lock_meta.file_type().is_symlink());

        let syn_meta = fs::symlink_metadata(dest_debug.join("deps").join("libsyn-123.rlib"))
            .expect("syn symlink metadata");
        assert!(syn_meta.file_type().is_symlink());

        let muta_meta = fs::symlink_metadata(dest_debug.join("deps").join("libmutarust-456.rlib"))
            .expect("mutarust copy metadata");
        assert!(muta_meta.file_type().is_file());

        let syn_fp_meta = fs::symlink_metadata(dest_debug.join(".fingerprint").join("syn-123"))
            .expect("syn fp metadata");
        assert!(syn_fp_meta.file_type().is_symlink());

        let muta_fp_meta =
            fs::symlink_metadata(dest_debug.join(".fingerprint").join("mutarust-456"))
                .expect("mutarust fp metadata");
        assert!(muta_fp_meta.file_type().is_dir());
        assert!(!muta_fp_meta.file_type().is_symlink());
    }

    #[test]
    fn scratch_snapshot_keeps_target_and_removes_test_files() {
        let temporary =
            super::TemporaryWorkspace::create().expect("temporary workspace must be created");
        let target = temporary.path().join("target");
        fs::create_dir_all(&target).expect("target directory must be created");
        fs::write(target.join("cache"), b"build artifact")
            .expect("target artifact must be written");
        let mut snapshot =
            super::capture_scratch_snapshot(temporary.path()).expect("snapshot must capture");
        fs::write(temporary.path().join("created-by-test"), b"test output")
            .expect("test output must be written");

        let changed = snapshot.restore(None).expect("snapshot must restore");
        assert!(changed);
        assert_eq!(
            fs::read(target.join("cache")).expect("target artifact must remain"),
            b"build artifact"
        );
        assert!(!temporary.path().join("created-by-test").exists());
    }

    fn test_result(state: MutationState) -> MutationResult {
        MutationResult {
            source: PathBuf::from("src/lib.rs"),
            source_root: PathBuf::new(),
            stable_id: "a".repeat(32),
            blacklist_checksum: "b".repeat(32),
            line: 1,
            mutator: "conditional/bool-literal".to_owned(),
            diff: String::new(),
            state,
            error: None,
        }
    }

    #[test]
    fn classifies_a_crashed_test_run_as_a_run_time_failure() {
        // Captured from a `cargo test` run whose test binary aborted with a
        // stack overflow before libtest printed its summary.
        let stack_overflow = "\
    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.83s
     Running unittests src/lib.rs (target/debug/deps/counter-322173e80bbcfea2)

running 1 test
test tests::counts ...
thread 'tests::counts' has overflowed its stack
fatal runtime error: stack overflow
error: test failed, to rerun pass `--lib`

Caused by:
  process didn't exit successfully: \
             `target/debug/deps/counter-322173e80bbcfea2` (signal: 6, SIGABRT: process abort signal)";
        assert!(
            !cargo_failure_is_compile(stack_overflow),
            "a crashed test binary ran the mutant, so it is not a compile failure"
        );

        // Captured from a `cargo test` run whose test binary failed one
        // assertion and printed the normal failure summary.
        let assertion_failure = "\
running 1 test
test joins ... FAILED

failures:
    joins

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `--test detect`";
        assert!(!cargo_failure_is_compile(assertion_failure));

        // Captured from a `cargo test` run that could not build the mutant.
        let compile_failure = "\
error[E0308]: mismatched types
 --> src/lib.rs:1:46
  |
1 | pub fn joined() -> String { \"a\".to_owned() + \"b\".to_owned() }
  |                                              ^^^^^^^^^^^^^^ expected `&str`, found `String`
  |
error: could not compile `checked` (lib) due to 1 previous error";
        assert!(cargo_failure_is_compile(compile_failure));
    }
}
