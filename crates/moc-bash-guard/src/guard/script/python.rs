//! Ruff 负责语法和源码范围。先收集当前词法作用域的写入，再按调用点绑定形参。

use std::collections::HashMap;

use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, ExprContext, Stmt};
use ruff_text_size::Ranged;

use super::{Environment, Scan, Span, Value};

pub(super) fn inspect<'s>(scan: &mut Scan<'s>, envs: &'s [Environment]) {
    let options = ruff_python_parser::ParseOptions::from(ast::PySourceType::Python)
        .with_target_version(ast::PythonVersion::latest());
    let parsed = ruff_python_parser::parse_unchecked(scan.code, options)
        .try_into_module()
        .expect("Python 源码按模块解析");
    scan.invalid |= parsed.has_syntax_errors();
    let body = &parsed.syntax().body;
    for env in envs {
        if scan.exhausted {
            break;
        }
        scan.use_env(env);
        let mut py = Python {
            scan,
            scopes: vec![Scope::new(None, body)],
            current: 0,
        };
        py.visit_body(body);
        py.check_helpers();
    }
}

fn span(node: &impl Ranged) -> Span {
    (node.start().to_usize(), node.end().to_usize())
}

#[derive(Default)]
struct Binding<'a> {
    value: Value,
    mutable: bool,
    helper: Option<&'a ast::StmtFunctionDef>,
    called: bool,
    escaped: bool,
    active: bool,
}

#[derive(Default)]
struct Scope<'a> {
    parent: Option<usize>,
    class_body: bool,
    names: HashMap<&'a str, Binding<'a>>,
    functions: Vec<&'a ast::StmtFunctionDef>,
}

impl<'a> Scope<'a> {
    fn new(parent: Option<usize>, body: &'a [Stmt]) -> Self {
        let mut scope = Self {
            parent,
            ..Self::default()
        };
        scope.visit_body(body);
        scope
    }

    fn declare(&mut self, name: &'a str) -> &mut Binding<'a> {
        self.names
            .entry(name)
            .and_modify(|b| b.mutable = true)
            .or_default()
    }

    fn set(&mut self, name: &'a str, value: Value) {
        let binding = self.names.entry(name).or_default();
        if !binding.mutable {
            binding.value = value;
        }
    }
}

fn alias_name(alias: &ast::Alias) -> &str {
    alias
        .asname
        .as_ref()
        .map(|s| s.as_str())
        .unwrap_or_else(|| alias.name.as_str().split('.').next().unwrap())
}

impl<'a> Visitor<'a> for Scope<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => {
                self.declare(f.name.as_str()).helper = Some(f);
                self.functions.push(f);
            }
            Stmt::ClassDef(c) => {
                self.declare(c.name.as_str());
            }
            _ => visitor::walk_stmt(self, stmt),
        }
    }

    fn visit_alias(&mut self, alias: &'a ast::Alias) {
        self.declare(alias_name(alias));
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(n) if n.ctx != ExprContext::Load => {
                self.declare(n.id.as_str());
            }
            Expr::Lambda(_) => {}
            _ => visitor::walk_expr(self, expr),
        }
    }
}

struct Python<'a, 'b, 's> {
    scan: &'b mut Scan<'s>,
    scopes: Vec<Scope<'a>>,
    current: usize,
}

impl<'a> Python<'a, '_, '_> {
    fn owner(&self, name: &str) -> Option<usize> {
        let mut i = self.current;
        while !self.scopes[i].names.contains_key(name) {
            i = self.scopes[i].parent?;
        }
        Some(i)
    }

    fn load(&mut self, name: &str) -> Value {
        let Some(i) = self.owner(name) else {
            return Value::py_module(name);
        };
        let binding = self.scopes[i].names.get_mut(name).unwrap();
        if binding.helper.is_some() {
            binding.escaped = true;
        }
        if matches!(binding.value, Value::Unknown) {
            Value::delete_api(name)
        } else {
            binding.value.clone()
        }
    }

    fn bind(&mut self, target: &'a Expr, value: Value) {
        let elements = match target {
            Expr::Name(n) => return self.scopes[self.current].set(n.id.as_str(), value),
            Expr::Tuple(t) => &t.elts,
            Expr::List(l) => &l.elts,
            _ => return self.visit_expr(target),
        };
        for (index, target) in elements.iter().enumerate() {
            let item = value
                .elements()
                .filter(|items| items.len() == elements.len())
                .map(|items| items[index].clone())
                .unwrap_or_default();
            self.bind(target, item);
        }
    }

    // global / nonlocal 的赋值影响已有绑定，不能继续沿用调用前的常量值。
    fn mark_outer_writes(&mut self, names: &[ast::Identifier], global: bool) {
        for name in names {
            let name = name.as_str();
            if !self.scopes[self.current].names.contains_key(name) {
                continue;
            }
            let mut scope = if global {
                Some(0)
            } else {
                self.scopes[self.current].parent
            };
            while let Some(i) = scope {
                if let Some(binding) = self.scopes[i].names.get_mut(name) {
                    binding.value = Value::Unknown;
                    binding.mutable = true;
                    break;
                }
                scope = self.scopes[i].parent;
            }
        }
    }

    fn check_helpers(&mut self) {
        for i in 0..self.scopes[self.current].functions.len() {
            let f = self.scopes[self.current].functions[i];
            let binding = &self.scopes[self.current].names[f.name.as_str()];
            if !binding.called || binding.escaped || binding.mutable || !f.decorator_list.is_empty()
            {
                self.invoke(self.current, f, &[], &[]);
            }
        }
    }

    fn invoke(
        &mut self,
        owner: usize,
        f: &'a ast::StmtFunctionDef,
        args: &[Value],
        kw: &[(&str, Value)],
    ) -> Value {
        let binding = self.scopes[owner].names.get_mut(f.name.as_str()).unwrap();
        if binding.active || !self.scan.call_step() {
            self.scan.exhausted = true;
            return Value::Unknown;
        }
        binding.active = true;
        binding.called = true;
        // 类属性不属于方法的外层词法作用域。
        let parent = if self.scopes[owner].class_body {
            self.scopes[owner].parent
        } else {
            Some(owner)
        };
        let mut scope = Scope::new(parent, &f.body);
        for (i, p) in f.parameters.iter_non_variadic_params().enumerate() {
            let name = p.parameter.name.as_str();
            scope.declare(name);
            let value = args
                .get(i)
                .or_else(|| kw.iter().find(|(k, _)| *k == name).map(|(_, v)| v));
            scope.set(name, value.cloned().unwrap_or_default());
        }
        for p in f.parameters.vararg.iter().chain(&f.parameters.kwarg) {
            scope.declare(p.name.as_str());
        }
        let caller = self.current;
        self.current = self.scopes.len();
        self.scopes.push(scope);
        let mut result = Value::Unknown;
        let mut straight_line = true;
        for (i, stmt) in f.body.iter().enumerate() {
            if straight_line
                && i + 1 == f.body.len()
                && let Stmt::Return(ret) = stmt
                && let Some(value) = &ret.value
            {
                result = self.eval(value);
            } else {
                straight_line &= matches!(
                    stmt,
                    Stmt::Assign(_)
                        | Stmt::AnnAssign(_)
                        | Stmt::Expr(_)
                        | Stmt::Import(_)
                        | Stmt::ImportFrom(_)
                );
                self.visit_stmt(stmt);
            }
        }
        self.check_helpers();
        self.scopes.pop();
        self.current = caller;
        self.scopes[owner]
            .names
            .get_mut(f.name.as_str())
            .unwrap()
            .active = false;
        result
    }

    fn call(&mut self, call: &'a ast::ExprCall) -> Value {
        let helper = if let Expr::Name(n) = &*call.func
            && let Some(i) = self.owner(n.id.as_str())
        {
            let binding = &self.scopes[i].names[n.id.as_str()];
            binding
                .helper
                .filter(|f| !binding.mutable && f.decorator_list.is_empty())
                .map(|f| (i, f))
        } else {
            None
        };
        let function = if helper.is_none() {
            self.eval(&call.func)
        } else {
            Value::Unknown
        };
        let mut spread = false;
        let args: Vec<_> = call
            .arguments
            .args
            .iter()
            .map(|arg| {
                spread |= matches!(arg, Expr::Starred(_));
                let value = self.eval(arg);
                if spread { Value::Unknown } else { value }
            })
            .collect();
        let kw: Vec<_> = call
            .arguments
            .keywords
            .iter()
            .map(|k| {
                (
                    k.arg.as_ref().map(|s| s.as_str()).unwrap_or("**"),
                    self.eval(&k.value),
                )
            })
            .collect();
        if let Some((i, f)) = helper {
            return self.invoke(i, f, &args, &kw);
        }
        self.scan.call(function, args, &kw, span(call))
    }

    fn eval(&mut self, expr: &'a Expr) -> Value {
        if !self.scan.enter() {
            return Value::Unknown;
        }
        let value = self.expr(expr);
        self.scan.leave();
        value
    }

    fn expr(&mut self, expr: &'a Expr) -> Value {
        match expr {
            Expr::Name(name) => self.load(name.id.as_str()),
            Expr::StringLiteral(s) => Value::Exact(s.value.to_str().into()),
            Expr::NumberLiteral(n) => match &n.value {
                ast::Number::Int(n) => Value::Exact(n.to_string()),
                _ => Value::Unknown,
            },
            Expr::NoneLiteral(_) => Value::Null,
            Expr::Attribute(a) => self.eval(&a.value).member(a.attr.as_str()),
            Expr::Subscript(s) => {
                let base = self.eval(&s.value);
                let key = self.eval(&s.slice);
                if s.ctx != ExprContext::Load {
                    base.invalidate();
                    return Value::Unknown;
                }
                base.index(key)
            }
            Expr::If(expr) => {
                self.visit_expr(&expr.test);
                Value::Choice([self.eval(&expr.body), self.eval(&expr.orelse)].into())
            }
            Expr::Call(call) => self.call(call),
            Expr::BinOp(b) => {
                let parts = vec![self.eval(&b.left), self.eval(&b.right)];
                match b.op {
                    ast::Operator::Add => self.scan.concat(parts),
                    ast::Operator::Div => self.scan.join(parts, true),
                    _ => Value::Unknown,
                }
            }
            Expr::List(l) => self.sequence(&l.elts),
            Expr::Tuple(t) => self.sequence(&t.elts),
            Expr::Dict(d) => {
                let mut items = HashMap::new();
                let mut complete = true;
                for item in &d.items {
                    let key = item.key.as_ref().map(|x| self.eval(x));
                    let value = self.eval(&item.value);
                    if let Some(Value::Exact(key)) = key {
                        items.insert(key, value);
                    } else {
                        complete = false;
                    }
                }
                if complete {
                    Value::object(items)
                } else {
                    Value::Unknown
                }
            }
            Expr::FString(f) => {
                let mut parts = Vec::new();
                for part in f.value.iter() {
                    match part {
                        ast::FStringPartRef::Literal(s) => {
                            parts.push(Value::Exact(s.value.to_string()))
                        }
                        ast::FStringPartRef::FString(s) => {
                            for e in &s.elements {
                                parts.push(match e {
                                    ast::InterpolatedStringElement::Literal(l) => {
                                        Value::Exact(l.value.to_string())
                                    }
                                    ast::InterpolatedStringElement::Interpolation(i)
                                        if i.format_spec.is_none()
                                            && i.debug_text.is_none()
                                            && matches!(
                                                i.conversion,
                                                ast::ConversionFlag::None
                                                    | ast::ConversionFlag::Str
                                            ) =>
                                    {
                                        self.eval(&i.expression)
                                    }
                                    _ => {
                                        self.visit_interpolated_string_element(e);
                                        Value::Unknown
                                    }
                                });
                            }
                        }
                    }
                }
                self.scan.concat(parts)
            }
            Expr::Lambda(l) => {
                let mut scope = Scope::new(Some(self.current), &[]);
                if let Some(params) = &l.parameters {
                    self.visit_parameters(params);
                    for p in params.iter_non_variadic_params() {
                        scope.declare(p.parameter.name.as_str());
                    }
                }
                let caller = self.current;
                self.current = self.scopes.len();
                self.scopes.push(scope);
                self.visit_expr(&l.body);
                self.scopes.pop();
                self.current = caller;
                Value::Unknown
            }
            _ => {
                visitor::walk_expr(self, expr);
                Value::Unknown
            }
        }
    }

    fn sequence(&mut self, elements: &'a [Expr]) -> Value {
        let values: Vec<_> = elements.iter().map(|e| self.eval(e)).collect();
        if elements.iter().any(|e| matches!(e, Expr::Starred(_))) {
            Value::Unknown
        } else {
            Value::sequence(values)
        }
    }
}

impl<'a> Visitor<'a> for Python<'a, '_, '_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        self.eval(expr);
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if !self.scan.enter() {
            return;
        }
        match stmt {
            Stmt::Import(import) => {
                for alias in &import.names {
                    let name = alias_name(alias);
                    let module = if alias.asname.is_some() {
                        alias.name.as_str()
                    } else {
                        name
                    };
                    self.scopes[self.current].set(name, Value::py_module(module));
                }
            }
            Stmt::ImportFrom(import) => {
                let module = import
                    .module
                    .as_ref()
                    .map(|m| Value::py_module(m.as_str()))
                    .unwrap_or_default();
                for alias in &import.names {
                    self.scopes[self.current].set(
                        alias_name(alias),
                        module.clone().member(alias.name.as_str()),
                    );
                }
            }
            Stmt::Assign(a) => {
                let value = self.eval(&a.value);
                for target in &a.targets {
                    self.bind(target, value.clone());
                }
            }
            Stmt::AnnAssign(a) => {
                self.visit_annotation(&a.annotation);
                let value = a.value.as_ref().map(|x| self.eval(x)).unwrap_or_default();
                self.bind(&a.target, value);
            }
            Stmt::Global(s) => self.mark_outer_writes(&s.names, true),
            Stmt::Nonlocal(s) => self.mark_outer_writes(&s.names, false),
            Stmt::For(f) => {
                let values = self.eval(&f.iter);
                if let Some(items) = values.elements() {
                    for item in items {
                        if values.elements().is_none() || !self.scan.iteration() {
                            break;
                        }
                        self.bind(&f.target, item.clone());
                        self.visit_body(&f.body);
                    }
                }
                if values.elements().is_none() {
                    self.bind(&f.target, Value::Unknown);
                    self.visit_body(&f.body);
                }
                self.bind(&f.target, Value::Unknown);
                self.visit_body(&f.orelse);
            }
            Stmt::With(w) => {
                for item in &w.items {
                    let value = self.eval(&item.context_expr);
                    if let Some(target) = &item.optional_vars {
                        self.bind(target, value);
                    }
                }
                self.visit_body(&w.body);
            }
            Stmt::FunctionDef(f) => {
                for d in &f.decorator_list {
                    self.visit_decorator(d);
                }
                self.visit_parameters(&f.parameters);
                if let Some(ret) = &f.returns {
                    self.visit_annotation(ret);
                }
            }
            Stmt::ClassDef(c) => {
                for d in &c.decorator_list {
                    self.visit_decorator(d);
                }
                if let Some(args) = &c.arguments {
                    self.visit_arguments(args);
                }
                let caller = self.current;
                self.current = self.scopes.len();
                let mut scope = Scope::new(Some(caller), &c.body);
                scope.class_body = true;
                self.scopes.push(scope);
                self.visit_body(&c.body);
                self.check_helpers();
                self.scopes.pop();
                self.current = caller;
            }
            _ => visitor::walk_stmt(self, stmt),
        }
        self.scan.leave();
    }
}
