use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Arm, BinOp, Block, Expr, ExprAssign, ExprBinary, ExprCall, ExprForLoop, ExprIf, ExprLit,
    ExprMethodCall, ExprRepeat, ExprUnary, ExprWhile, Lit, Local, UnOp,
};

use crate::Mutation;
use crate::control_flow::{
    add_nonempty_block, for_body_insertion_offset, is_false_literal, removable_statement,
    starts_with_current_loop_break,
};
use crate::expression::{
    adjust_float, adjust_integer, arithmetic_assignment_replacement, arithmetic_base_replacement,
    arithmetic_bitwise_replacement, assign_invert_replacement, conditional_negated_replacement,
    expression_comparison_replacement, expression_logical_replacement, zero_float,
};
use crate::mutator::span_range;

pub(crate) const FUSED_COUNT: usize = 23;

const SLOT_ARITHMETIC_ASSIGN_INVERT: usize = 0;
const SLOT_ARITHMETIC_ASSIGNMENT: usize = 1;
const SLOT_ARITHMETIC_BASE: usize = 2;
const SLOT_ARITHMETIC_BITWISE: usize = 3;
const SLOT_ARITHMETIC_NEGATE: usize = 4;
const SLOT_BRANCH_CASE: usize = 5;
const SLOT_BRANCH_ELSE: usize = 6;
const SLOT_BRANCH_IF: usize = 7;
const SLOT_CONDITIONAL_BOOL: usize = 8;
const SLOT_CONDITIONAL_NEGATED: usize = 9;
const SLOT_CONDITIONAL_NOT: usize = 10;
const SLOT_EXPRESSION_COMPARISON: usize = 11;
const SLOT_EXPRESSION_ERROR_GUARD: usize = 12;
const SLOT_EXPRESSION_LOGICAL: usize = 13;
const SLOT_EXPRESSION_REMOVE: usize = 14;
const SLOT_EXPRESSION_STRING: usize = 15;
const SLOT_LOOP_CONDITION: usize = 16;
const SLOT_LOOP_RANGE_BREAK: usize = 17;
const SLOT_NUMBERS_DECREMENTER: usize = 18;
const SLOT_NUMBERS_FLOAT_NEGATE: usize = 19;
const SLOT_NUMBERS_INCREMENTER: usize = 20;
const SLOT_STATEMENT_REMOVE: usize = 21;
const SLOT_STATEMENT_REMOVE_SELF_ASSIGN: usize = 22;

pub(crate) fn fused_slot(name: &str) -> Option<usize> {
    const NAMES: [&str; FUSED_COUNT] = [
        "arithmetic/assign_invert",
        "arithmetic/assignment",
        "arithmetic/base",
        "arithmetic/bitwise",
        "arithmetic/negate",
        "branch/case",
        "branch/else",
        "branch/if",
        "conditional/bool-literal",
        "conditional/negated",
        "conditional/not",
        "expression/comparison",
        "expression/error-guard",
        "expression/logical",
        "expression/remove",
        "expression/string-literal",
        "loop/condition",
        "loop/range_break",
        "numbers/decrementer",
        "numbers/float-negate",
        "numbers/incrementer",
        "statement/remove",
        "statement/remove-self-assign",
    ];
    NAMES.binary_search(&name).ok()
}

pub(crate) fn collect_fused_mutations(
    source: &str,
    file: &syn::File,
    enabled_mask: u32,
) -> [Vec<Mutation>; FUSED_COUNT] {
    let mut visitor = FusedVisitor {
        source,
        enabled_mask,
        in_repeat_len: false,
        buckets: std::array::from_fn(|_| Vec::new()),
    };
    visitor.visit_file(file);
    visitor.buckets
}

struct FusedVisitor<'a> {
    source: &'a str,
    enabled_mask: u32,
    in_repeat_len: bool,
    buckets: [Vec<Mutation>; FUSED_COUNT],
}

impl FusedVisitor<'_> {
    #[inline]
    fn enabled(&self, slot: usize) -> bool {
        (self.enabled_mask & (1u32 << slot)) != 0
    }

    fn push_span(&mut self, slot: usize, span: proc_macro2::Span, replacement: &str) {
        if let Some(range) = span_range(self.source, span) {
            self.buckets[slot].push(Mutation::new(range, replacement));
        }
    }

    fn add_bool_literal(&mut self, expression: &Expr) {
        let Expr::Lit(ExprLit {
            lit: Lit::Bool(literal),
            ..
        }) = expression
        else {
            return;
        };
        let replacement = if literal.value { "false" } else { "true" };
        self.push_span(SLOT_CONDITIONAL_BOOL, literal.span(), replacement);
    }

    fn add_conditional_not(&mut self, expression: &Expr) {
        let Expr::Unary(ExprUnary {
            op: UnOp::Not(operator),
            ..
        }) = expression
        else {
            return;
        };
        self.push_span(SLOT_CONDITIONAL_NOT, operator.span(), "");
    }

    fn add_string_operand(&mut self, expression: &Expr) {
        let Expr::Lit(ExprLit {
            lit: Lit::Str(literal),
            ..
        }) = expression
        else {
            return;
        };
        if !literal.value().is_empty() {
            self.push_span(SLOT_EXPRESSION_STRING, literal.span(), "\"\"");
        }
    }

    fn add_error_guard(&mut self, expression: &Expr) {
        let Expr::MethodCall(call) = expression else {
            return;
        };
        if !call.args.is_empty() {
            return;
        }
        let replacement = match call.method.to_string().as_str() {
            "is_err" | "is_none" => "false",
            "is_ok" | "is_some" => "true",
            _ => return,
        };
        self.push_span(SLOT_EXPRESSION_ERROR_GUARD, call.span(), replacement);
    }

    fn visit_binary_operators(&mut self, expression: &ExprBinary) {
        type BinOpReplacer = fn(&BinOp) -> Option<&'static str>;
        const OPS: [(usize, BinOpReplacer); 7] = [
            (SLOT_ARITHMETIC_ASSIGN_INVERT, assign_invert_replacement),
            (
                SLOT_ARITHMETIC_ASSIGNMENT,
                arithmetic_assignment_replacement,
            ),
            (SLOT_ARITHMETIC_BASE, arithmetic_base_replacement),
            (SLOT_ARITHMETIC_BITWISE, arithmetic_bitwise_replacement),
            (SLOT_CONDITIONAL_NEGATED, conditional_negated_replacement),
            (
                SLOT_EXPRESSION_COMPARISON,
                expression_comparison_replacement,
            ),
            (SLOT_EXPRESSION_LOGICAL, expression_logical_replacement),
        ];
        for (slot, replace) in OPS {
            if self.enabled(slot) {
                if let Some(replacement) = replace(&expression.op) {
                    self.push_span(slot, expression.op.span(), replacement);
                }
            }
        }
    }

    fn visit_binary_logical_operands(&mut self, expression: &ExprBinary) {
        if !matches!(expression.op, BinOp::And(_) | BinOp::Or(_)) {
            return;
        }
        if self.enabled(SLOT_CONDITIONAL_NOT) {
            self.add_conditional_not(&expression.left);
            self.add_conditional_not(&expression.right);
        }
        if self.enabled(SLOT_EXPRESSION_REMOVE) {
            let replacement = if matches!(expression.op, BinOp::And(_)) {
                "true"
            } else {
                "false"
            };
            self.push_span(SLOT_EXPRESSION_REMOVE, expression.left.span(), replacement);
            self.push_span(SLOT_EXPRESSION_REMOVE, expression.right.span(), replacement);
        }
    }

    fn visit_number_literal(&mut self, expression: &ExprLit) {
        match &expression.lit {
            Lit::Int(literal) => {
                if self.enabled(SLOT_NUMBERS_INCREMENTER) {
                    if let Some((range, repl)) = adjust_integer(self.source, literal, 1) {
                        self.buckets[SLOT_NUMBERS_INCREMENTER].push(Mutation::new(range, repl));
                    }
                }
                if self.enabled(SLOT_NUMBERS_DECREMENTER) {
                    if let Some((range, repl)) = adjust_integer(self.source, literal, -1) {
                        self.buckets[SLOT_NUMBERS_DECREMENTER].push(Mutation::new(range, repl));
                    }
                }
            }
            Lit::Float(literal) => self.visit_float_literal(literal),
            _ => {}
        }
    }

    fn visit_float_literal(&mut self, literal: &syn::LitFloat) {
        if self.enabled(SLOT_NUMBERS_INCREMENTER) {
            if let Some((range, repl)) = adjust_float(self.source, literal, 1) {
                self.buckets[SLOT_NUMBERS_INCREMENTER].push(Mutation::new(range, repl));
            }
        }
        if self.enabled(SLOT_NUMBERS_DECREMENTER) {
            if let Some((range, repl)) = adjust_float(self.source, literal, -1) {
                self.buckets[SLOT_NUMBERS_DECREMENTER].push(Mutation::new(range, repl));
            }
        }
        if self.enabled(SLOT_NUMBERS_FLOAT_NEGATE) {
            if let Some((range, repl)) = zero_float(self.source, literal) {
                self.buckets[SLOT_NUMBERS_FLOAT_NEGATE].push(Mutation::new(range, repl));
            }
        }
    }
}

impl<'ast> Visit<'ast> for FusedVisitor<'_> {
    skip_non_expression_syntax!();

    fn visit_expr_binary(&mut self, expression: &'ast ExprBinary) {
        self.visit_binary_operators(expression);
        self.visit_binary_logical_operands(expression);
        if self.enabled(SLOT_EXPRESSION_STRING)
            && matches!(expression.op, BinOp::Eq(_) | BinOp::Ne(_))
        {
            self.add_string_operand(&expression.left);
            self.add_string_operand(&expression.right);
        }
        visit::visit_expr_binary(self, expression);
    }

    fn visit_expr_unary(&mut self, expression: &'ast ExprUnary) {
        if self.enabled(SLOT_ARITHMETIC_NEGATE) {
            if let UnOp::Neg(operator) = &expression.op {
                self.push_span(SLOT_ARITHMETIC_NEGATE, operator.span(), "");
            }
        }
        visit::visit_expr_unary(self, expression);
    }

    fn visit_expr_lit(&mut self, expression: &'ast ExprLit) {
        if !self.in_repeat_len {
            self.visit_number_literal(expression);
        }
    }

    fn visit_expr_repeat(&mut self, expression: &'ast ExprRepeat) {
        self.visit_expr(&expression.expr);
        let previous = self.in_repeat_len;
        self.in_repeat_len = true;
        self.visit_expr(&expression.len);
        self.in_repeat_len = previous;
    }

    fn visit_local(&mut self, local: &'ast Local) {
        if self.enabled(SLOT_CONDITIONAL_BOOL) {
            if let Some(initializer) = &local.init {
                self.add_bool_literal(&initializer.expr);
            }
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_assign(&mut self, assignment: &'ast ExprAssign) {
        if self.enabled(SLOT_CONDITIONAL_BOOL) {
            self.add_bool_literal(&assignment.right);
        }
        visit::visit_expr_assign(self, assignment);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if self.enabled(SLOT_CONDITIONAL_BOOL) {
            for argument in &call.args {
                self.add_bool_literal(argument);
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        if self.enabled(SLOT_CONDITIONAL_BOOL) {
            for argument in &call.args {
                self.add_bool_literal(argument);
            }
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_if(&mut self, expression: &'ast ExprIf) {
        if self.enabled(SLOT_CONDITIONAL_NOT) {
            self.add_conditional_not(&expression.cond);
        }
        if self.enabled(SLOT_EXPRESSION_ERROR_GUARD) {
            self.add_error_guard(&expression.cond);
        }
        if self.enabled(SLOT_BRANCH_IF) {
            add_nonempty_block(
                self.source,
                &mut self.buckets[SLOT_BRANCH_IF],
                &expression.then_branch,
            );
        }
        if self.enabled(SLOT_BRANCH_ELSE) {
            if let Some((_, branch)) = &expression.else_branch {
                if let Expr::Block(block) = branch.as_ref() {
                    add_nonempty_block(
                        self.source,
                        &mut self.buckets[SLOT_BRANCH_ELSE],
                        &block.block,
                    );
                }
            }
        }
        visit::visit_expr_if(self, expression);
    }

    fn visit_expr_while(&mut self, expression: &'ast ExprWhile) {
        if self.enabled(SLOT_CONDITIONAL_NOT) {
            self.add_conditional_not(&expression.cond);
        }
        if self.enabled(SLOT_LOOP_CONDITION) && !is_false_literal(&expression.cond) {
            self.push_span(SLOT_LOOP_CONDITION, expression.cond.span(), "false");
        }
        visit::visit_expr_while(self, expression);
    }

    fn visit_expr_for_loop(&mut self, expression: &'ast ExprForLoop) {
        if self.enabled(SLOT_LOOP_RANGE_BREAK)
            && !starts_with_current_loop_break(&expression.body, expression.label.as_ref())
        {
            if let Some(offset) = for_body_insertion_offset(self.source, expression) {
                self.buckets[SLOT_LOOP_RANGE_BREAK].push(Mutation::new(offset..offset, " break;"));
            }
        }
        visit::visit_expr_for_loop(self, expression);
    }

    fn visit_arm(&mut self, arm: &'ast Arm) {
        if self.enabled(SLOT_BRANCH_CASE) {
            match arm.body.as_ref() {
                Expr::Block(block) => {
                    add_nonempty_block(
                        self.source,
                        &mut self.buckets[SLOT_BRANCH_CASE],
                        &block.block,
                    );
                }
                Expr::Tuple(tuple) if tuple.elems.is_empty() => {}
                body => self.push_span(SLOT_BRANCH_CASE, body.span(), "{}"),
            }
        }
        visit::visit_arm(self, arm);
    }

    fn visit_block(&mut self, block: &'ast Block) {
        if self.enabled(SLOT_STATEMENT_REMOVE) {
            for statement in &block.stmts {
                if removable_statement(statement) {
                    self.push_span(SLOT_STATEMENT_REMOVE, statement.span(), "");
                }
            }
        }
        visit::visit_block(self, block);
    }

    fn visit_stmt(&mut self, statement: &'ast syn::Stmt) {
        if self.enabled(SLOT_STATEMENT_REMOVE_SELF_ASSIGN) {
            if let syn::Stmt::Expr(Expr::Assign(assignment), Some(_)) = statement {
                if crate::value::is_safe_self_assignment(assignment) {
                    self.push_span(SLOT_STATEMENT_REMOVE_SELF_ASSIGN, statement.span(), "");
                }
            }
        }
        visit::visit_stmt(self, statement);
    }
}
