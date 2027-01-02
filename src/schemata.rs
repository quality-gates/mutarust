use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use crate::mutator::span_range;

pub(crate) const ACTIVE_MUTANT_VARIABLE: &str = "MUTARUST_ACTIVE_MUTANT";

pub(crate) struct SourceEdit {
    pub(crate) id: u32,
    pub(crate) range: Range<usize>,
    pub(crate) replacement: String,
}

pub(crate) struct ArmSpan {
    pub(crate) id: u32,
    pub(crate) range: Range<usize>,
}

pub(crate) struct NodeSpan {
    pub(crate) ids: Vec<u32>,
    pub(crate) range: Range<usize>,
}

pub(crate) struct RewrittenSource {
    pub(crate) text: String,
    pub(crate) included: Vec<u32>,
    pub(crate) excluded: Vec<u32>,
    pub(crate) arm_spans: Vec<ArmSpan>,
    pub(crate) node_spans: Vec<NodeSpan>,
}

pub(crate) struct CompiledTestExecutable {
    pub(crate) path: PathBuf,
    pub(crate) package_dir: Option<PathBuf>,
    pub(crate) package_name: String,
    pub(crate) target_name: String,
    pub(crate) target_kinds: Vec<String>,
}

#[derive(Default)]
pub(crate) struct WorkspaceSchemataScan {
    pub(crate) has_doctests: bool,
    pub(crate) has_deny_lints: bool,
    pub(crate) has_env_clear: bool,
    pub(crate) uses_manifest_dir: bool,
}

pub(crate) struct CompilerErrorSpan {
    pub(crate) file_name: String,
    pub(crate) byte_start: usize,
    pub(crate) byte_end: usize,
}

pub(crate) struct CargoJsonOutput {
    pub(crate) executables: Vec<CompiledTestExecutable>,
    pub(crate) error_spans: Vec<CompilerErrorSpan>,
}

pub(crate) struct PruneResult {
    pub(crate) pruned_ids: BTreeSet<u32>,
    pub(crate) unmapped_files: BTreeSet<PathBuf>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum NodeKind {
    Expr,
    Block,
    Stmt,
}

struct NodeEntry {
    range: Range<usize>,
    kind: NodeKind,
    mod_depth: usize,
}

pub(crate) fn rewrite_source(source: &str, edits: &[SourceEdit]) -> RewrittenSource {
    let all_ids = || edits.iter().map(|edit| edit.id).collect::<Vec<_>>();
    let Ok(file) = syn::parse_file(source) else {
        return empty_rewrite(source, all_ids());
    };
    if is_no_std(&file) {
        return empty_rewrite(source, all_ids());
    }
    let nodes = NodeCollector::collect(source, &file);
    let (chosen, mut excluded) = assign_edits_to_nodes(&nodes, edits);
    if chosen.is_empty() {
        return empty_rewrite(source, all_ids());
    }
    let mut renderer = Renderer::new(source, chosen);
    let Some(mut rewritten) = renderer.render_root() else {
        return empty_rewrite(source, all_ids());
    };
    rewritten.push_str(&active_mutant_function());
    if syn::parse_file(&rewritten).is_err() {
        return empty_rewrite(source, all_ids());
    }
    let included = renderer.included_ids();
    excluded.sort_unstable();
    RewrittenSource {
        text: rewritten,
        included,
        excluded,
        arm_spans: renderer.arm_spans,
        node_spans: renderer.node_spans,
    }
}

fn empty_rewrite(source: &str, excluded: Vec<u32>) -> RewrittenSource {
    RewrittenSource {
        text: source.to_owned(),
        included: Vec::new(),
        excluded,
        arm_spans: Vec::new(),
        node_spans: Vec::new(),
    }
}

fn is_no_std(file: &syn::File) -> bool {
    file.attrs.iter().any(|attr| attr.path().is_ident("no_std"))
}

struct NodeCollector<'a> {
    source: &'a str,
    mod_depth: usize,
    blocked_places: BTreeSet<(usize, usize)>,
    nodes: Vec<NodeEntry>,
}

impl<'a> NodeCollector<'a> {
    fn collect(source: &'a str, file: &syn::File) -> Vec<NodeEntry> {
        let mut collector = Self {
            source,
            mod_depth: 0,
            blocked_places: BTreeSet::new(),
            nodes: Vec::new(),
        };
        collector.visit_file(file);
        collector.nodes
    }

    fn block_place(&mut self, span: Span) {
        if let Some(range) = span_range(self.source, span) {
            self.blocked_places.insert((range.start, range.end));
        }
    }

    fn block_expr_tree(&mut self, expr: &syn::Expr) {
        struct SubtreeBlocker<'a, 'b> {
            collector: &'a mut NodeCollector<'b>,
        }
        impl<'ast> Visit<'ast> for SubtreeBlocker<'_, '_> {
            fn visit_expr(&mut self, expr: &'ast syn::Expr) {
                self.collector.block_place(expr.span());
                visit::visit_expr(self, expr);
            }

            fn visit_block(&mut self, block: &'ast syn::Block) {
                self.collector.block_place(block.span());
                visit::visit_block(self, block);
            }

            fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
                self.collector.block_place(stmt.span());
                visit::visit_stmt(self, stmt);
            }
        }
        SubtreeBlocker { collector: self }.visit_expr(expr);
    }

    fn push(&mut self, span: Span, kind: NodeKind) {
        let Some(range) = span_range(self.source, span) else {
            return;
        };
        if self.blocked_places.contains(&(range.start, range.end)) {
            return;
        }
        self.nodes.push(NodeEntry {
            range,
            kind,
            mod_depth: self.mod_depth,
        });
    }
}

impl<'ast> Visit<'ast> for NodeCollector<'_> {
    fn visit_pat(&mut self, _pattern: &'ast syn::Pat) {}

    fn visit_type(&mut self, _kind: &'ast syn::Type) {}

    fn visit_generic_argument(&mut self, _argument: &'ast syn::GenericArgument) {}

    fn visit_item_const(&mut self, _item: &'ast syn::ItemConst) {}

    fn visit_item_static(&mut self, _item: &'ast syn::ItemStatic) {}

    fn visit_impl_item_const(&mut self, _item: &'ast syn::ImplItemConst) {}

    fn visit_trait_item_const(&mut self, _item: &'ast syn::TraitItemConst) {}

    fn visit_expr_const(&mut self, _expr: &'ast syn::ExprConst) {}

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if item.sig.constness.is_none() {
            visit::visit_item_fn(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if item.sig.constness.is_none() {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        if item.sig.constness.is_none() {
            visit::visit_trait_item_fn(self, item);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if item.content.is_some() {
            self.mod_depth += 1;
            visit::visit_item_mod(self, item);
            self.mod_depth -= 1;
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.push(block.span(), NodeKind::Block);
        visit::visit_block(self, block);
    }

    fn visit_stmt(&mut self, statement: &'ast syn::Stmt) {
        match statement {
            syn::Stmt::Expr(_, Some(_)) => self.push(statement.span(), NodeKind::Stmt),
            syn::Stmt::Macro(item) if item.semi_token.is_some() => {
                self.push(statement.span(), NodeKind::Stmt);
            }
            syn::Stmt::Item(_) => return,
            _ => {}
        }
        visit::visit_stmt(self, statement);
    }

    fn visit_expr(&mut self, expression: &'ast syn::Expr) {
        self.record_place_operands(expression);
        if !matches!(expression, syn::Expr::Let(_) | syn::Expr::Block(_)) {
            self.push(expression.span(), NodeKind::Expr);
        }
        visit::visit_expr(self, expression);
    }
}

impl NodeCollector<'_> {
    fn record_place_operands(&mut self, expression: &syn::Expr) {
        match expression {
            syn::Expr::Assign(assign) => self.block_place(assign.left.span()),
            syn::Expr::Binary(binary) => self.record_binary_operands(binary),
            syn::Expr::Index(index) => self.block_expr_tree(&index.index),
            syn::Expr::Unary(unary) if is_literal_expr(&unary.expr) => {
                self.block_expr_tree(&unary.expr);
            }
            syn::Expr::Reference(reference) => self.block_place(reference.expr.span()),
            syn::Expr::MethodCall(call) => self.block_place(call.receiver.span()),
            syn::Expr::Field(field) => self.block_place(field.base.span()),
            _ => {}
        }
    }

    fn record_binary_operands(&mut self, binary: &syn::ExprBinary) {
        if is_assignment_op(&binary.op) {
            self.block_place(binary.left.span());
        }
        if is_const_checked_rhs_op(&binary.op) {
            self.block_expr_tree(&binary.right);
        }
        if is_literal_expr(&binary.left) && is_literal_expr(&binary.right) {
            self.block_expr_tree(&binary.left);
            self.block_expr_tree(&binary.right);
        }
        if !is_assignment_op(&binary.op) {
            if matches!(binary.left.as_ref(), syn::Expr::Binary(_)) {
                self.block_place(binary.left.span());
            }
            if matches!(binary.right.as_ref(), syn::Expr::Binary(_)) {
                self.block_place(binary.right.span());
            }
        }
    }
}

fn is_const_checked_rhs_op(op: &syn::BinOp) -> bool {
    matches!(
        op,
        syn::BinOp::Div(_)
            | syn::BinOp::Rem(_)
            | syn::BinOp::Shl(_)
            | syn::BinOp::Shr(_)
            | syn::BinOp::DivAssign(_)
            | syn::BinOp::RemAssign(_)
            | syn::BinOp::ShlAssign(_)
            | syn::BinOp::ShrAssign(_)
    )
}

fn is_literal_expr(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Lit(_) => true,
        syn::Expr::Unary(unary) => is_literal_expr(&unary.expr),
        syn::Expr::Paren(paren) => is_literal_expr(&paren.expr),
        _ => false,
    }
}

fn is_assignment_op(op: &syn::BinOp) -> bool {
    matches!(
        op,
        syn::BinOp::AddAssign(_)
            | syn::BinOp::SubAssign(_)
            | syn::BinOp::MulAssign(_)
            | syn::BinOp::DivAssign(_)
            | syn::BinOp::RemAssign(_)
            | syn::BinOp::BitXorAssign(_)
            | syn::BinOp::BitAndAssign(_)
            | syn::BinOp::BitOrAssign(_)
            | syn::BinOp::ShlAssign(_)
            | syn::BinOp::ShrAssign(_)
    )
}

struct ChosenNode<'a> {
    range: Range<usize>,
    kind: NodeKind,
    mod_depth: usize,
    edits: Vec<&'a SourceEdit>,
}

fn assign_edits_to_nodes<'a>(
    nodes: &[NodeEntry],
    edits: &'a [SourceEdit],
) -> (Vec<ChosenNode<'a>>, Vec<u32>) {
    let mut grouped =
        BTreeMap::<(usize, Reverse<usize>), (NodeKind, usize, Vec<&SourceEdit>)>::new();
    let mut excluded = Vec::new();
    for edit in edits {
        if replacement_is_type_polymorphic(&edit.replacement) {
            excluded.push(edit.id);
            continue;
        }
        let Some(node) = best_enclosing_node(nodes, &edit.range) else {
            excluded.push(edit.id);
            continue;
        };
        grouped
            .entry((node.range.start, Reverse(node.range.end)))
            .or_insert_with(|| (node.kind, node.mod_depth, Vec::new()))
            .2
            .push(edit);
    }
    let chosen = grouped
        .into_iter()
        .map(
            |((start, Reverse(end)), (kind, mod_depth, edits))| ChosenNode {
                range: start..end,
                kind,
                mod_depth,
                edits,
            },
        )
        .collect();
    (chosen, excluded)
}

fn replacement_is_type_polymorphic(replacement: &str) -> bool {
    replacement.contains("Option::None") || replacement.contains("Default::default()")
}

fn best_enclosing_node<'a>(nodes: &'a [NodeEntry], edit: &Range<usize>) -> Option<&'a NodeEntry> {
    nodes
        .iter()
        .filter(|node| contains(&node.range, edit))
        .min_by_key(|node| (node.range.len(), node_kind_priority(node.kind)))
}

fn node_kind_priority(kind: NodeKind) -> u8 {
    match kind {
        NodeKind::Block => 0,
        NodeKind::Expr => 1,
        NodeKind::Stmt => 2,
    }
}

fn contains(node: &Range<usize>, edit: &Range<usize>) -> bool {
    edit.start <= edit.end && node.start <= edit.start && node.end >= edit.end
}

fn inside(node: &Range<usize>, interval: &Range<usize>) -> bool {
    interval.start <= node.start && node.end <= interval.end && node != interval
}

struct Renderer<'a> {
    source: &'a str,
    chosen: Vec<ChosenNode<'a>>,
    output: String,
    arm_spans: Vec<ArmSpan>,
    node_spans: Vec<NodeSpan>,
}

impl<'a> Renderer<'a> {
    fn new(source: &'a str, chosen: Vec<ChosenNode<'a>>) -> Self {
        Self {
            source,
            chosen,
            output: String::with_capacity(source.len().saturating_mul(2)),
            arm_spans: Vec::new(),
            node_spans: Vec::new(),
        }
    }

    fn render_root(&mut self) -> Option<String> {
        self.render_interval(&(0..self.source.len()))?;
        Some(std::mem::take(&mut self.output))
    }

    fn included_ids(&self) -> Vec<u32> {
        let mut ids = self.arm_spans.iter().map(|arm| arm.id).collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    fn render_interval(&mut self, interval: &Range<usize>) -> Option<()> {
        let child_indices = self.child_node_indices(interval);
        let mut cursor = interval.start;
        for index in child_indices {
            let range = self.chosen[index].range.clone();
            if range.end <= cursor {
                continue;
            }
            if range.start < cursor {
                return None;
            }
            self.output.push_str(self.source.get(cursor..range.start)?);
            self.render_node(index)?;
            cursor = range.end;
        }
        self.output.push_str(self.source.get(cursor..interval.end)?);
        Some(())
    }

    fn child_node_indices(&self, interval: &Range<usize>) -> Vec<usize> {
        self.chosen
            .iter()
            .enumerate()
            .filter(|(_, node)| inside(&node.range, interval))
            .map(|(index, _)| index)
            .collect()
    }

    fn render_node(&mut self, index: usize) -> Option<()> {
        let kind = self.chosen[index].kind;
        let mod_depth = self.chosen[index].mod_depth;
        let range = self.chosen[index].range.clone();
        let node_start = self.output.len();
        let (open, close) = match kind {
            NodeKind::Expr => ("(match ", " })"),
            NodeKind::Block | NodeKind::Stmt => ("{ match ", " } }"),
        };
        self.output.push_str(open);
        push_active_mutant_call(&mut self.output, mod_depth);
        self.output.push_str(" { ");
        let ids = self.render_arms(index, &range)?;
        self.output.push_str("_ => { ");
        self.render_interval(&range)?;
        self.output.push_str(" }");
        self.output.push_str(close);
        let node_end = self.output.len();
        self.node_spans.push(NodeSpan {
            ids,
            range: node_start..node_end,
        });
        Some(())
    }

    fn render_arms(&mut self, index: usize, range: &Range<usize>) -> Option<Vec<u32>> {
        let edit_count = self.chosen[index].edits.len();
        let mut ids = Vec::with_capacity(edit_count);
        for edit_index in 0..edit_count {
            let edit = self.chosen[index].edits[edit_index];
            let arm_start = self.output.len();
            let before = self.source.get(range.start..edit.range.start)?;
            let after = self.source.get(edit.range.end..range.end)?;
            self.output.push_str(&edit.id.to_string());
            self.output.push_str(" => { ");
            self.output.push_str(before);
            self.output.push_str(&edit.replacement);
            self.output.push_str(after);
            self.output.push_str(" }, ");
            let arm_end = self.output.len();
            self.arm_spans.push(ArmSpan {
                id: edit.id,
                range: arm_start..arm_end,
            });
            ids.push(edit.id);
        }
        Some(ids)
    }
}

fn push_active_mutant_call(output: &mut String, mod_depth: usize) {
    for _ in 0..mod_depth {
        output.push_str("super::");
    }
    output.push_str("__mutarust_active_mutant()");
}

fn active_mutant_function() -> String {
    format!(
        "\n#[doc(hidden)]\n#[allow(dead_code)]\n#[inline]\nfn __mutarust_active_mutant() -> u32 {{\n    static ACTIVE: ::std::sync::OnceLock<u32> = ::std::sync::OnceLock::new();\n    *ACTIVE.get_or_init(|| {{\n        ::std::env::var({ACTIVE_MUTANT_VARIABLE:?})\n            .ok()\n            .and_then(|value| value.parse().ok())\n            .unwrap_or(u32::MAX)\n    }})\n}}\n"
    )
}

pub(crate) fn parse_cargo_json_messages(text: &str) -> CargoJsonOutput {
    let mut executables = Vec::new();
    let mut error_spans = Vec::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match value.get("reason").and_then(serde_json::Value::as_str) {
            Some("compiler-artifact") => {
                if let Some(executable) = parse_artifact_executable(&value) {
                    executables.push(executable);
                }
            }
            Some("compiler-message") => {
                if let Some(message) = value.get("message") {
                    collect_error_spans_from_message(message, &mut error_spans);
                }
            }
            _ => {}
        }
    }
    CargoJsonOutput {
        executables,
        error_spans,
    }
}

fn parse_artifact_executable(value: &serde_json::Value) -> Option<CompiledTestExecutable> {
    if !value
        .get("profile")
        .and_then(|profile| profile.get("test"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let path = value
        .get("executable")
        .and_then(serde_json::Value::as_str)?;
    let target = value.get("target")?;
    let target_name = target.get("name")?.as_str()?.to_owned();
    let target_kinds = target
        .get("kind")?
        .as_array()?
        .iter()
        .filter_map(|item| item.as_str().map(ToOwned::to_owned))
        .collect::<Vec<_>>();
    let package_name = parse_package_name(value).unwrap_or_default();
    let package_dir = value
        .get("manifest_path")
        .and_then(serde_json::Value::as_str)
        .and_then(|manifest| Path::new(manifest).parent())
        .map(Path::to_path_buf);
    Some(CompiledTestExecutable {
        path: PathBuf::from(path),
        package_dir,
        package_name,
        target_name,
        target_kinds,
    })
}

fn parse_package_name(value: &serde_json::Value) -> Option<String> {
    let package_id = value.get("package_id")?.as_str()?;
    if let Some(after_hash) = package_id.rsplit('#').next() {
        let name = after_hash.split('@').next().unwrap_or(after_hash);
        if !name.is_empty() && !name.contains(' ') {
            return Some(name.to_owned());
        }
    }
    package_id.split_whitespace().next().map(ToOwned::to_owned)
}

fn collect_error_spans_from_message(
    message: &serde_json::Value,
    spans_out: &mut Vec<CompilerErrorSpan>,
) {
    if message.get("level").and_then(serde_json::Value::as_str) != Some("error") {
        return;
    }
    collect_spans_array(message.get("spans"), spans_out);
    if let Some(children) = message
        .get("children")
        .and_then(serde_json::Value::as_array)
    {
        for child in children {
            collect_spans_array(child.get("spans"), spans_out);
        }
    }
}

fn collect_spans_array(value: Option<&serde_json::Value>, spans_out: &mut Vec<CompilerErrorSpan>) {
    let Some(spans) = value.and_then(serde_json::Value::as_array) else {
        return;
    };
    for span in spans {
        record_span(span, spans_out);
    }
}

fn record_span(span: &serde_json::Value, spans_out: &mut Vec<CompilerErrorSpan>) {
    if let (Some(file_name), Some(start), Some(end)) = (
        span.get("file_name").and_then(serde_json::Value::as_str),
        span.get("byte_start").and_then(serde_json::Value::as_u64),
        span.get("byte_end").and_then(serde_json::Value::as_u64),
    ) {
        spans_out.push(CompilerErrorSpan {
            file_name: file_name.to_owned(),
            byte_start: start as usize,
            byte_end: end as usize,
        });
    }
    if let Some(callsite) = span
        .get("expansion")
        .and_then(|expansion| expansion.get("span"))
    {
        record_span(callsite, spans_out);
    }
}

pub(crate) fn prune_from_errors(
    rewritten_by_copied_path: &BTreeMap<PathBuf, RewrittenSource>,
    copied_workspace: &Path,
    error_spans: &[CompilerErrorSpan],
) -> PruneResult {
    let mut pruned_ids = BTreeSet::new();
    let mut files_with_errors = BTreeSet::new();
    let mut files_mapped = BTreeSet::new();
    for error in error_spans {
        let Some((path, rewritten)) =
            resolve_rewritten_file(rewritten_by_copied_path, copied_workspace, &error.file_name)
        else {
            continue;
        };
        files_with_errors.insert(path.clone());
        let range = error.byte_start..error.byte_end;
        let mapped = map_error_range(rewritten, &range, &mut pruned_ids);
        if mapped {
            files_mapped.insert(path);
        }
    }
    let unmapped_files = files_with_errors
        .into_iter()
        .filter(|path| !files_mapped.contains(path))
        .collect();
    PruneResult {
        pruned_ids,
        unmapped_files,
    }
}

fn resolve_rewritten_file<'a>(
    rewritten: &'a BTreeMap<PathBuf, RewrittenSource>,
    copied_workspace: &Path,
    file_name: &str,
) -> Option<(PathBuf, &'a RewrittenSource)> {
    let candidate = Path::new(file_name);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        copied_workspace.join(candidate)
    };
    if let Some(found) = rewritten.get(&resolved) {
        return Some((resolved, found));
    }
    let canonical = fs::canonicalize(&resolved).ok()?;
    rewritten
        .iter()
        .find(|(path, _)| fs::canonicalize(path).ok().as_deref() == Some(canonical.as_path()))
        .map(|(path, source)| (path.clone(), source))
}

fn map_error_range(
    rewritten: &RewrittenSource,
    error_range: &Range<usize>,
    pruned_ids: &mut BTreeSet<u32>,
) -> bool {
    let mut matched_arm = false;
    for arm in &rewritten.arm_spans {
        if spans_overlap(&arm.range, error_range) {
            pruned_ids.insert(arm.id);
            matched_arm = true;
        }
    }
    if matched_arm {
        return true;
    }
    let Some(node) = rewritten
        .node_spans
        .iter()
        .filter(|node| spans_overlap(&node.range, error_range))
        .min_by_key(|node| node.range.len())
    else {
        return false;
    };
    pruned_ids.extend(node.ids.iter().copied());
    true
}

fn spans_overlap(left: &Range<usize>, right: &Range<usize>) -> bool {
    if right.start == right.end {
        left.start <= right.start && right.start <= left.end
    } else {
        left.start < right.end && right.start < left.end
    }
}

pub(crate) fn inspect_schemata_workspace(
    root: &Path,
    excluded_roots: &[PathBuf],
) -> WorkspaceSchemataScan {
    let mut scan = WorkspaceSchemataScan::default();
    scan_workspace_dir(root, excluded_roots, false, &mut scan);
    scan
}

fn scan_workspace_dir(
    directory: &Path,
    excluded_roots: &[PathBuf],
    in_non_doctest_dir: bool,
    scan: &mut WorkspaceSchemataScan,
) {
    let Ok(entries) = fs::read_dir(directory) else {
        mark_scan_conservative(scan);
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            mark_scan_conservative(scan);
            return;
        };
        scan_workspace_entry(&entry, excluded_roots, in_non_doctest_dir, scan);
    }
}

fn scan_workspace_entry(
    entry: &fs::DirEntry,
    excluded_roots: &[PathBuf],
    in_non_doctest_dir: bool,
    scan: &mut WorkspaceSchemataScan,
) {
    let path = entry.path();
    if excluded_roots.contains(&path) {
        return;
    }
    let Ok(file_type) = entry.file_type() else {
        mark_scan_conservative(scan);
        return;
    };
    if file_type.is_dir() {
        if !is_skipped_scan_dir(&path) {
            let non_doctest = in_non_doctest_dir || is_non_doctest_dir(&path);
            scan_workspace_dir(&path, excluded_roots, non_doctest, scan);
        }
    } else if path.extension().is_some_and(|ext| ext == "rs") {
        scan_rust_source_file(&path, in_non_doctest_dir, scan);
    } else if path.file_name().and_then(|n| n.to_str()) == Some("Cargo.toml") {
        scan_manifest_lints(&path, scan);
    }
}

fn scan_manifest_lints(path: &Path, scan: &mut WorkspaceSchemataScan) {
    let Ok(text) = fs::read_to_string(path) else {
        mark_scan_conservative(scan);
        return;
    };
    if text.contains("[lints") || text.contains(".lints]") {
        scan.has_deny_lints = true;
    }
}

fn scan_rust_source_file(path: &Path, in_non_doctest_dir: bool, scan: &mut WorkspaceSchemataScan) {
    let Ok(text) = fs::read_to_string(path) else {
        mark_scan_conservative(scan);
        return;
    };
    if !in_non_doctest_dir && !scan.has_doctests && source_has_doctests(&text) {
        scan.has_doctests = true;
    }
    scan.has_deny_lints |= source_has_deny_lints(&text);
    scan.has_env_clear |= source_clears_env(&text);
    scan.uses_manifest_dir |= text.contains("CARGO_MANIFEST_DIR");
}

fn mark_scan_conservative(scan: &mut WorkspaceSchemataScan) {
    scan.has_doctests = true;
    scan.has_deny_lints = true;
    scan.has_env_clear = true;
    scan.uses_manifest_dir = true;
}

fn is_skipped_scan_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "target" | ".git"))
}

fn is_non_doctest_dir(path: &Path) -> bool {
    let is_cargo_special = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "tests" | "benches" | "examples"));
    is_cargo_special
        && path
            .parent()
            .is_some_and(|parent| parent.join("Cargo.toml").is_file())
}

pub(crate) fn source_has_deny_lints(source: &str) -> bool {
    has_keyword_before_paren(source, "deny") || has_keyword_before_paren(source, "forbid")
}

fn has_keyword_before_paren(source: &str, keyword: &str) -> bool {
    let mut rest = source;
    while let Some(index) = rest.find(keyword) {
        let after = &rest[index + keyword.len()..];
        if after.trim_start().starts_with('(') {
            return true;
        }
        rest = after;
    }
    false
}

fn source_clears_env(source: &str) -> bool {
    source.contains("env_clear") || source.contains(ACTIVE_MUTANT_VARIABLE)
}

pub(crate) fn source_has_doctests(source: &str) -> bool {
    if source.contains("/**") || source.contains("/*!") || has_doc_attribute(source) {
        return true;
    }
    source.lines().any(line_has_doctest_code)
}

fn has_doc_attribute(source: &str) -> bool {
    let mut rest = source;
    while let Some(index) = rest.find('#') {
        let after = &rest[index + 1..];
        let after_hash = after.trim_start();
        let trimmed = after_hash
            .strip_prefix('!')
            .unwrap_or(after_hash)
            .trim_start();
        if let Some(inside) = trimmed.strip_prefix('[') {
            if let Some(after_doc) = inside.trim_start().strip_prefix("doc") {
                if after_doc
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_whitespace() || ch == '=' || ch == '(')
                {
                    return true;
                }
            }
        }
        rest = after;
    }
    false
}

fn line_has_doctest_code(line: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(doc_body) = trimmed
        .strip_prefix("///")
        .or_else(|| trimmed.strip_prefix("//!"))
    else {
        return false;
    };
    if doc_body.starts_with('/') {
        return false;
    }
    doc_body.contains("```")
        || doc_body.contains("~~~")
        || doc_body.starts_with("     ")
        || doc_body.starts_with('\t')
        || doc_body.starts_with(" \t")
}

#[cfg(test)]
mod tests {
    use super::{SourceEdit, rewrite_source, source_has_deny_lints, source_has_doctests};

    #[test]
    fn plain_doc_comments_are_not_doctests() {
        assert!(!source_has_doctests(
            "/// Adds one.\npub fn f(x: i32) -> i32 { x + 1 }\n"
        ));
        assert!(source_has_doctests(
            "/// ```\n/// assert_eq!(1, 1);\n/// ```\n"
        ));
        assert!(source_has_doctests(
            "/// ~~~\n/// assert_eq!(1, 1);\n/// ~~~\n"
        ));
        assert!(source_has_doctests("///     let x = 1;\n"));
        assert!(source_has_doctests(
            "#[doc = \"```\\n1\\n```\"]\npub fn f() {}\n"
        ));
        assert!(source_has_doctests(
            "#![doc = include_str!(\"../README.md\")]\npub fn f() {}\n"
        ));
        assert!(source_has_doctests(
            "#[ doc = include_str!(\"../README.md\")]\npub fn f() {}\n"
        ));
        assert!(source_has_doctests(
            "# ![ doc = include_str!(\"../README.md\") ]\npub fn f() {}\n"
        ));
        assert!(source_has_deny_lints("#![deny (unused_variables)]\n"));
        assert!(source_has_deny_lints("#[forbid(unsafe_code)]\n"));
        assert!(!source_has_deny_lints("fn deny_access() {}\n"));
    }

    #[test]
    fn division_by_literal_attaches_to_binary_expression_to_preserve_compile_errors() {
        for source in [
            "pub fn div(x: i32) -> i32 {\n    x / (1)\n}\n",
            "pub fn div(x: i32) -> i32 {\n    x / { 1 }\n}\n",
        ] {
            let one = source.find('1').expect("literal 1");
            let edits = vec![SourceEdit {
                id: 0,
                range: one..one + 1,
                replacement: "0".to_owned(),
            }];
            let rewritten = rewrite_source(source, &edits);
            assert_eq!(rewritten.included, vec![0]);
            assert!(
                rewritten.text.contains("0 => { x / (0) }")
                    || rewritten.text.contains("0 => { x / { 0 } }"),
                "divisor mutation must stay inside binary arm: {}",
                rewritten.text
            );
        }
    }

    #[test]
    fn binary_operator_chain_preserves_precedence_at_outer_binary_expression() {
        let source = "pub fn check(a: bool, b: bool, c: bool) -> bool {\n    a && b && c\n}\n";
        let first_and = source.find("&&").expect("first &&");
        let edits = vec![SourceEdit {
            id: 0,
            range: first_and..first_and + 2,
            replacement: "||".to_owned(),
        }];
        let rewritten = rewrite_source(source, &edits);
        assert_eq!(rewritten.included, vec![0]);
        assert!(
            rewritten.text.contains("0 => { a || b && c }"),
            "rewritten source must evaluate precedence across the full binary chain: {}",
            rewritten.text
        );
    }

    #[test]
    fn rewrites_nested_expressions_and_skips_const_items() {
        let source = "\
const LIMIT: i32 = 1 + 2;
pub fn calc(a: i32, b: i32) -> i32 {
    if a > 0 && b < 10 {
        a + b
    } else {
        a - 1
    }
}
";
        let const_plus = source.find('+').expect("const plus");
        let fn_plus = source[const_plus + 1..].find('+').expect("fn plus") + const_plus + 1;
        let edits = vec![
            SourceEdit {
                id: 0,
                range: const_plus..const_plus + 1,
                replacement: "-".to_owned(),
            },
            SourceEdit {
                id: 1,
                range: fn_plus..fn_plus + 1,
                replacement: "-".to_owned(),
            },
        ];
        let rewritten = rewrite_source(source, &edits);
        assert_eq!(rewritten.included, vec![1]);
        assert_eq!(rewritten.excluded, vec![0]);
        assert!(rewritten.text.contains("fn __mutarust_active_mutant()"));
        assert!(syn::parse_file(&rewritten.text).is_ok());
    }

    #[test]
    fn polymorphic_replacements_defer_to_individual_compilation() {
        let source =
            "fn generic_context<T>(_: Option<T>) {}\npub fn call() { generic_context(Some(1)); }\n";
        let start = source.find("Some(1)").expect("Some(1)");
        let edits = vec![SourceEdit {
            id: 0,
            range: start..start + "Some(1)".len(),
            replacement: "::core::option::Option::None".to_owned(),
        }];
        let rewritten = rewrite_source(source, &edits);
        assert!(rewritten.included.is_empty());
        assert_eq!(rewritten.excluded, vec![0]);
    }
}
