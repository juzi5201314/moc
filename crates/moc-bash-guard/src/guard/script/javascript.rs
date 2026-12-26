//! Oxc 提供词法绑定和写引用；只对可定位的局部函数按调用点代入参数。

use std::collections::HashMap;

use oxc_allocator::Allocator;
use oxc_ast::{AstKind, ast::*};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_semantic::{ScopeFlags, Scoping, SemanticBuilder, SymbolId};
use oxc_span::{GetSpan, SourceType};

use super::{Environment, Scan, Span, Value};

pub(super) fn inspect<'s>(scan: &mut Scan<'s>, envs: &'s [Environment]) {
    let arena = Allocator::default();
    let source_type = SourceType::unambiguous().with_typescript(true);
    let parsed = Parser::new(&arena, scan.code, source_type).parse();
    scan.invalid |= parsed.fatal_error || !parsed.diagnostics.is_empty();
    if parsed.fatal_error {
        return;
    }
    let built = SemanticBuilder::new_compiler()
        .with_build_nodes(true)
        .build(&parsed.program);
    scan.invalid |= !built.diagnostics.is_empty();
    let scoping = built.semantic.scoping();
    // SymbolId 为 Oxc 按声明连续分配的下标；遮蔽同名外层变量不会复用其槽位。
    let mut slots = vec![Slot::default(); scoping.symbols_len()];
    for id in scoping.symbol_ids() {
        debug_assert!(id.index() < slots.len());
        let slot = &mut slots[id.index()];
        slot.mutable =
            scoping.symbol_is_mutated(id) || !scoping.symbol_redeclarations(id).is_empty();
        if slot.mutable {
            continue;
        }
        slot.helper = match built.semantic.symbol_declaration(id).kind() {
            AstKind::Function(f) if f.is_function_declaration() => Some(Helper::Function(f)),
            AstKind::VariableDeclarator(decl)
                if matches!(decl.id, BindingPattern::BindingIdentifier(_)) =>
            {
                match decl.init.as_ref().map(Expression::get_inner_expression) {
                    Some(Expression::ArrowFunctionExpression(f)) => Some(Helper::Arrow(f)),
                    Some(Expression::FunctionExpression(f)) => Some(Helper::Function(f)),
                    _ => None,
                }
            }
            _ => None,
        };
        if slot.helper.is_some() {
            slot.escaped = scoping.get_resolved_references(id).any(|r| {
                !matches!(built.semantic.nodes().parent_kind(r.node_id()), AstKind::CallExpression(call)
                    if call.callee.span() == built.semantic.nodes().kind(r.node_id()).span())
            });
        }
    }
    for env in envs {
        if scan.exhausted {
            break;
        }
        scan.use_env(env);
        let mut js = Js {
            scan,
            scoping,
            slots: slots.clone(),
        };
        js.visit_program(&parsed.program);
        // 函数作为值逃逸或没有已知调用者时，仍用未知实参检查其函数体。
        for i in 0..js.slots.len() {
            let slot = &js.slots[i];
            if slot.helper.is_some() && (!slot.called || slot.escaped) {
                js.invoke(i, &[]);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Helper<'a> {
    Function(&'a Function<'a>),
    Arrow(&'a ArrowFunctionExpression<'a>),
}

#[derive(Default, Clone)]
struct Slot<'a> {
    value: Value,
    mutable: bool,
    helper: Option<Helper<'a>>,
    called: bool,
    escaped: bool,
    active: bool,
}

struct Js<'a, 'b, 's> {
    scan: &'b mut Scan<'s>,
    scoping: &'b Scoping,
    slots: Vec<Slot<'a>>,
}

fn span(node: &impl GetSpan) -> Span {
    let s = node.span();
    (s.start as usize, s.end as usize)
}

impl<'a> Js<'a, '_, '_> {
    fn reference(&self, id: &IdentifierReference<'_>) -> Option<SymbolId> {
        self.scoping
            .get_reference(id.reference_id.get()?)
            .symbol_id()
    }

    fn write_member(&mut self, member: &MemberExpression<'a>) {
        let base = self.eval(member.object());
        if let MemberExpression::ComputedMemberExpression(m) = member {
            self.visit_expression(&m.expression);
        }
        base.invalidate();
    }

    fn bind(&mut self, pattern: &BindingPattern<'a>, value: Value) {
        match pattern {
            BindingPattern::BindingIdentifier(id) => {
                if let Some(id) = id.symbol_id.get() {
                    let slot = &mut self.slots[id.index()];
                    if !slot.mutable {
                        slot.value = value;
                    }
                }
            }
            BindingPattern::ObjectPattern(p) => {
                for prop in &p.properties {
                    let item = prop
                        .key
                        .static_name()
                        .and_then(|k| k.as_str().map(|s| value.clone().member(s)))
                        .unwrap_or_default();
                    self.visit_property_key(&prop.key);
                    self.bind(&prop.value, item);
                }
            }
            BindingPattern::ArrayPattern(p) => {
                for (index, part) in p.elements.iter().enumerate() {
                    if let Some(pattern) = part.as_binding_pattern() {
                        let item = value
                            .elements()
                            .and_then(|items| items.get(index))
                            .cloned()
                            .unwrap_or_default();
                        self.bind(pattern, item);
                    }
                }
            }
            BindingPattern::AssignmentPattern(p) => {
                self.visit_expression(&p.right);
                self.bind(&p.left, value);
            }
        }
    }

    fn invoke(&mut self, index: usize, args: &[Value]) -> Value {
        let slot = &mut self.slots[index];
        if slot.active || !self.scan.call_step() {
            self.scan.exhausted = true;
            return Value::Unknown;
        }
        slot.active = true;
        slot.called = true;
        let (params, body, expr) = match slot.helper.unwrap() {
            Helper::Function(f) => (&f.params, f.body.as_deref(), None),
            Helper::Arrow(f) => (&f.params, f.get_function_body(), f.get_expression()),
        };
        for (i, param) in params.items.iter().enumerate() {
            if let Some(init) = &param.initializer {
                self.visit_expression(init);
            }
            self.bind(&param.pattern, args.get(i).cloned().unwrap_or_default());
        }
        let result = if let Some(expr) = expr {
            self.eval(expr)
        } else if let Some(body) = body {
            let mut result = Value::Unknown;
            let mut straight_line = true;
            for (i, stmt) in body.statements.iter().enumerate() {
                if straight_line
                    && i + 1 == body.statements.len()
                    && let Statement::ReturnStatement(ret) = stmt
                    && let Some(arg) = &ret.argument
                {
                    result = self.eval(arg);
                } else {
                    straight_line &= matches!(
                        stmt,
                        Statement::VariableDeclaration(_) | Statement::ExpressionStatement(_)
                    );
                    self.visit_statement(stmt);
                }
            }
            result
        } else {
            Value::Unknown
        };
        self.slots[index].active = false;
        result
    }

    fn call(&mut self, call: &CallExpression<'a>) -> Value {
        let callee = call.callee.get_inner_expression();
        let helper = if let Expression::Identifier(id) = callee
            && let Some(symbol) = self.reference(id)
            && self.slots[symbol.index()].helper.is_some()
        {
            Some(symbol.index())
        } else {
            None
        };
        let function = if helper.is_some() {
            Value::Unknown
        } else {
            self.eval(callee)
        };
        let mut args = Vec::new();
        let mut spread = false;
        for arg in &call.arguments {
            if let Some(expr) = arg.as_expression() {
                let value = self.eval(expr);
                args.push(if spread { Value::Unknown } else { value });
            } else {
                self.visit_argument(arg);
                spread = true;
                args.push(Value::Unknown);
            }
        }
        if let Some(index) = helper {
            return self.invoke(index, &args);
        }
        self.scan.call(function, args, &[], span(call))
    }

    fn eval(&mut self, expr: &Expression<'a>) -> Value {
        if !self.scan.enter() {
            return Value::Unknown;
        }
        let value = self.expr(expr.get_inner_expression());
        self.scan.leave();
        value
    }

    fn expr(&mut self, expr: &Expression<'a>) -> Value {
        match expr {
            Expression::StringLiteral(s) => s
                .value
                .as_str()
                .map(|s| Value::Exact(s.into()))
                .unwrap_or_default(),
            Expression::NumericLiteral(n) => Value::Exact(n.value.to_string()),
            Expression::Identifier(id) => {
                let Some(symbol) = self.reference(id) else {
                    return Value::js_module(id.name.as_str());
                };
                let index = symbol.index();
                if self.slots[index].helper.is_some() {
                    // 作为回调或返回值逃逸时，在当前闭包环境内检查，不能等下次调用覆盖捕获值。
                    self.slots[index].escaped = false;
                    self.invoke(index, &[]);
                    return Value::Unknown;
                }
                let value = &self.slots[index].value;
                if matches!(value, Value::Unknown) {
                    Value::delete_api(id.name.as_str())
                } else {
                    value.clone()
                }
            }
            Expression::StaticMemberExpression(m) => {
                self.eval(&m.object).member(m.property.name.as_str())
            }
            Expression::ComputedMemberExpression(m) => {
                self.eval(&m.object).index(self.eval(&m.expression))
            }
            Expression::CallExpression(call) => self.call(call),
            Expression::AwaitExpression(expr) => self.eval(&expr.argument),
            Expression::ConditionalExpression(c) => {
                self.visit_expression(&c.test);
                Value::Choice([self.eval(&c.consequent), self.eval(&c.alternate)].into())
            }
            Expression::UnaryExpression(u)
                if u.operator.as_str() == "delete"
                    && let Some(member) = u.argument.as_member_expression() =>
            {
                self.write_member(member);
                Value::Unknown
            }
            Expression::TemplateLiteral(t) => {
                let mut parts = Vec::new();
                for (i, quasi) in t.quasis.iter().enumerate() {
                    parts.push(
                        quasi
                            .value
                            .cooked
                            .and_then(|s| s.as_str())
                            .map(|s| Value::Exact(s.into()))
                            .unwrap_or_default(),
                    );
                    if let Some(expr) = t.expressions.get(i) {
                        parts.push(self.eval(expr));
                    }
                }
                self.scan.concat(parts)
            }
            Expression::BinaryExpression(b) if b.operator.as_str() == "+" => {
                let parts = vec![self.eval(&b.left), self.eval(&b.right)];
                self.scan.concat(parts)
            }
            Expression::ArrayExpression(array) => {
                let mut values = Vec::new();
                let mut spread = false;
                for elem in &array.elements {
                    if let Some(expr) = elem.as_expression() {
                        values.push(self.eval(expr));
                    } else {
                        self.visit_array_expression_element(elem);
                        spread |= matches!(elem, ArrayExpressionElement::SpreadElement(_));
                        values.push(Value::Unknown);
                    }
                }
                if spread {
                    Value::Unknown
                } else {
                    Value::sequence(values)
                }
            }
            Expression::ObjectExpression(obj) => {
                let mut items = HashMap::new();
                let mut complete = true;
                for prop in &obj.properties {
                    if let ObjectPropertyKind::ObjectProperty(p) = prop
                        && let Some(key) = p.key.static_name()
                        && let Some(key) = key.as_str()
                    {
                        items.insert(key.to_owned(), self.eval(&p.value));
                    } else {
                        self.visit_object_property_kind(prop);
                        complete = false;
                    }
                }
                if complete {
                    Value::object(items)
                } else {
                    Value::Unknown
                }
            }
            _ => {
                if let Expression::NewExpression(call) = expr
                    && call.callee.is_specific_id("Function")
                {
                    self.scan.unknown_code(span(call.as_ref()));
                }
                // 不支持外层表达式的值时，仍由 Oxc 访问全部子树（包括回调和插值）。
                walk::walk_expression(self, expr);
                Value::Unknown
            }
        }
    }
}

impl<'a> Visit<'a> for Js<'a, '_, '_> {
    fn visit_statement(&mut self, stmt: &Statement<'a>) {
        if self.scan.enter() {
            walk::walk_statement(self, stmt);
            self.scan.leave();
        }
    }

    fn visit_expression(&mut self, expr: &Expression<'a>) {
        self.eval(expr);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        self.call(call);
    }

    fn visit_simple_assignment_target(&mut self, target: &SimpleAssignmentTarget<'a>) {
        if let Some(member) = target.as_member_expression() {
            self.write_member(member);
        } else {
            walk::walk_simple_assignment_target(self, target);
        }
    }

    fn visit_function(&mut self, f: &Function<'a>, flags: ScopeFlags) {
        if f.id
            .as_ref()
            .and_then(|id| id.symbol_id.get())
            .is_some_and(|id| self.slots[id.index()].helper.is_some())
        {
            return;
        }
        walk::walk_function(self, f, flags);
    }

    fn visit_variable_declarator(&mut self, decl: &VariableDeclarator<'a>) {
        if decl
            .id
            .get_binding_identifier()
            .and_then(|id| id.symbol_id.get())
            .is_some_and(|id| self.slots[id.index()].helper.is_some())
        {
            return;
        }
        let value = decl
            .init
            .as_ref()
            .map(|expr| self.eval(expr))
            .unwrap_or_default();
        self.bind(&decl.id, value);
    }

    fn visit_import_declaration(&mut self, decl: &ImportDeclaration<'a>) {
        let module = decl
            .source
            .value
            .as_str()
            .map(Value::js_module)
            .unwrap_or_default();
        for spec in decl.specifiers.iter().flatten() {
            let slot = &mut self.slots[spec.symbol_id().index()];
            if slot.mutable {
                continue;
            }
            slot.value = match spec {
                ImportDeclarationSpecifier::ImportSpecifier(s) => {
                    module.clone().member(s.imported.name().as_str())
                }
                _ => module.clone(),
            };
        }
    }

    fn visit_for_of_statement(&mut self, stmt: &ForOfStatement<'a>) {
        let values = self.eval(&stmt.right);
        let ForStatementLeft::VariableDeclaration(decl) = &stmt.left else {
            self.visit_for_statement_left(&stmt.left);
            self.visit_statement(&stmt.body);
            return;
        };
        let Some(binding) = decl.declarations.first() else {
            return;
        };
        if let Some(items) = values.elements() {
            for value in items {
                if values.elements().is_none() || !self.scan.iteration() {
                    break;
                }
                self.bind(&binding.id, value.clone());
                self.visit_statement(&stmt.body);
            }
        }
        if values.elements().is_none() {
            self.bind(&binding.id, Value::Unknown);
            self.visit_statement(&stmt.body);
        }
    }
}
