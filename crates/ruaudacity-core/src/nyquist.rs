//! A subset Nyquist (XLISP-flavoured Lisp) interpreter for `.ny` plug-ins.
//!
//! This is an independent, from-scratch implementation of the small part of
//! the Nyquist language that simple Audacity-style generate/process/analyze
//! plug-ins use. It is **not** a port of Nyquist/XLISP and does not aim for
//! full compatibility.
//!
//! # Supported subset
//!
//! * Data: numbers (`f64`), strings, symbols, lists, booleans (`t` / `nil`),
//!   and sounds ([`Sound`]: deinterleaved `f32` channels + sample rate).
//! * Special forms: `quote`, `if`, `when`, `unless`, `progn`, `cond`,
//!   `and`, `or`, `let`, `let*`, `setq`, `defun`, `lambda`, `function`
//!   (`#'name`), `dotimes`.
//! * Arithmetic/comparison: `+ - * / mod rem min max abs sqrt sin cos tan
//!   exp log expt floor ceiling round truncate float 1+ 1-`, `= /= < > <= >=`,
//!   `eq equal null not zerop plusp minusp`.
//! * Lists: `list cons car cdr first rest length nth append reverse`.
//! * Strings/output: `format` (only `~a`, `~s`, `~%`, `~~` directives,
//!   destination `nil` or `t`), `print`, `error`.
//! * Audio built-ins operating on [`Sound`]:
//!   `osc`/`hzosc` (sine, `(osc freq [dur])`), `noise` (`(noise [dur])`,
//!   deterministic), `scale`, `sum`, `mult`, `sim` (alias of `sum`), `seq`
//!   (concatenate), `lp`/`hp` (one-pole low/high pass, `(lp sound cutoff)`),
//!   `env` (ADSR-style envelope sound:
//!   `(env attack decay sustain-level release peak duration)`),
//!   `pwl`/`pwlv` (piecewise-linear breakpoint envelope),
//!   `snd-length`, `snd-duration`, `snd-srate`, `snd-channels`,
//!   `sref` (`(sref sound frame-index [channel])`),
//!   `extract-abs` (`(extract-abs start-sec end-sec sound)`),
//!   `get-duration` (duration of `*track*`, or 1.0 when generating).
//!   `+`, `-`, `*` also accept sounds: sound+sound mixes, sound*number and
//!   sound*sound scale/multiply (shorter operand is zero-padded / treated
//!   as silence past its end for `+`, and as 0 for `*`).
//! * Plug-in variables: `*track*` (input sound or `nil`), `*selection*`
//!   (two-element list of start/end seconds, or `nil`), `*sound-srate*`,
//!   `*control-srate*` (same value; there is no separate control rate here).
//! * `.ny` header parsing ([`parse_plugin`]): `;nyquist plug-in`, `;version`,
//!   `;type generate|process|analyze|tool`, `;name`, `;action`, `;author`,
//!   `;copyright`, `;release`, and `;control` lines in both the modern form
//!   `;control var "Label" float "units" default min max` and the older form
//!   without units, plus `choice` controls
//!   (`;control var "Label" choice "A,B,C" 0`).
//!
//! # Limits (honest subset boundaries)
//!
//! * No macros (`defmacro`), no `setf` places, no arrays/objects, no
//!   streaming `snd-fetch`/`snd-*-` sample-by-sample API, no FFT (`snd-fft`),
//!   no wavetable tables for `osc` (a third argument is accepted and
//!   ignored; the waveform is always sine), no `at`/`stretch`/`cue`
//!   time-transformation environment, no file I/O from Lisp code.
//! * Sounds are fully materialised in memory (no lazy/streaming sounds);
//!   generated sounds are capped at [`MAX_SOUND_FRAMES`] frames.
//! * `lp`/`hp` are simple one-pole filters, not Nyquist's biquad designs,
//!   so their exact frequency response differs from real Nyquist.
//! * Evaluation recursion is capped ([`MAX_EVAL_DEPTH`]) so a runaway
//!   plug-in errors out instead of overflowing the stack.
//! * Numbers are all `f64`; there is no integer/rational distinction
//!   beyond what the arithmetic functions return.

use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

/// Hard cap on frames in any single generated/processed sound
/// (~37 minutes at 44.1 kHz), to keep a bad plug-in from OOMing the app.
pub const MAX_SOUND_FRAMES: usize = 100_000_000;
/// Cap on evaluator recursion depth.
pub const MAX_EVAL_DEPTH: usize = 128;

/// A materialised sound: deinterleaved channels plus a sample rate.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
}

impl Sound {
    pub fn mono(samples: Vec<f32>, sample_rate: u32) -> Self {
        Self {
            channels: vec![samples],
            sample_rate,
        }
    }

    pub fn silence(frames: usize, channels: usize, sample_rate: u32) -> Self {
        Self {
            channels: vec![vec![0.0; frames]; channels.max(1)],
            sample_rate,
        }
    }

    pub fn frames(&self) -> usize {
        self.channels.first().map(|c| c.len()).unwrap_or(0)
    }

    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    pub fn duration_sec(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / self.sample_rate as f64
        }
    }

    pub fn peak(&self) -> f32 {
        self.channels
            .iter()
            .flat_map(|c| c.iter())
            .fold(0.0f32, |m, s| m.max(s.abs()))
    }

    fn normalized(mut self) -> Self {
        if self.channels.is_empty() {
            self.channels.push(Vec::new());
        }
        let frames = self.channels.iter().map(|c| c.len()).max().unwrap_or(0);
        for ch in &mut self.channels {
            ch.resize(frames, 0.0);
        }
        self
    }
}

/// A Lisp value.
#[derive(Clone, Debug)]
pub enum Value {
    Nil,
    Bool(bool),
    Number(f64),
    Str(String),
    Symbol(String),
    List(Vec<Value>),
    Sound(Sound),
    /// Opaque function value (lambda closure or built-in name).
    Function(String),
}

impl Value {
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            Value::Bool(true) => Some(1.0),
            _ => None,
        }
    }

    pub fn as_sound(&self) -> Option<&Sound> {
        match self {
            Value::Sound(s) => Some(s),
            _ => None,
        }
    }

    /// Lisp-ish printed representation.
    pub fn display(&self) -> String {
        match self {
            Value::Nil => "nil".to_string(),
            Value::Bool(true) => "t".to_string(),
            Value::Bool(false) => "nil".to_string(),
            Value::Number(n) => fmt_number(*n),
            Value::Str(s) => s.clone(),
            Value::Symbol(s) => s.clone(),
            Value::List(items) => {
                let inner: Vec<String> = items.iter().map(|v| v.display()).collect();
                format!("({})", inner.join(" "))
            }
            Value::Sound(s) => format!(
                "#<sound {}ch {} frames @ {} Hz>",
                s.channel_count(),
                s.frames(),
                s.sample_rate
            ),
            Value::Function(name) => format!("#<function {name}>"),
        }
    }
}

fn fmt_number(n: f64) -> String {
    if n == n.trunc() && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display())
    }
}

// ---------------------------------------------------------------------------
// Tokenizer / parser
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Number(f64),
    Str(String),
    Symbol(String),
    List(Vec<Expr>),
    Quote(Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    LParen,
    RParen,
    Quote,
    FunctionQuote,
    Atom(String),
    Str(String),
}

fn tokenize(code: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        match c {
            c if c.is_whitespace() => i += 1,
            ';' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '(' => {
                out.push(Token::LParen);
                i += 1;
            }
            ')' => {
                out.push(Token::RParen);
                i += 1;
            }
            '\'' => {
                out.push(Token::Quote);
                i += 1;
            }
            '#' if i + 1 < chars.len() && chars[i + 1] == '\'' => {
                out.push(Token::FunctionQuote);
                i += 2;
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    match chars[i] {
                        '\\' if i + 1 < chars.len() => {
                            let n = chars[i + 1];
                            s.push(match n {
                                'n' => '\n',
                                't' => '\t',
                                other => other,
                            });
                            i += 2;
                        }
                        '"' => {
                            closed = true;
                            i += 1;
                            break;
                        }
                        ch => {
                            s.push(ch);
                            i += 1;
                        }
                    }
                }
                if !closed {
                    return Err("Unterminated string in Nyquist code".to_string());
                }
                out.push(Token::Str(s));
            }
            _ => {
                let start = i;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch.is_whitespace() || matches!(ch, '(' | ')' | ';' | '"' | '\'') {
                        break;
                    }
                    i += 1;
                }
                out.push(Token::Atom(chars[start..i].iter().collect()));
            }
        }
    }
    Ok(out)
}

fn parse_all(code: &str) -> Result<Vec<Expr>, String> {
    let tokens = tokenize(code)?;
    let mut pos = 0;
    let mut exprs = Vec::new();
    while pos < tokens.len() {
        exprs.push(parse_expr(&tokens, &mut pos)?);
    }
    Ok(exprs)
}

fn parse_expr(tokens: &[Token], pos: &mut usize) -> Result<Expr, String> {
    let tok = tokens
        .get(*pos)
        .ok_or_else(|| "Unexpected end of Nyquist code".to_string())?
        .clone();
    *pos += 1;
    match tok {
        Token::LParen => {
            let mut items = Vec::new();
            loop {
                match tokens.get(*pos) {
                    None => return Err("Unbalanced '(' in Nyquist code".to_string()),
                    Some(Token::RParen) => {
                        *pos += 1;
                        break;
                    }
                    _ => items.push(parse_expr(tokens, pos)?),
                }
            }
            Ok(Expr::List(items))
        }
        Token::RParen => Err("Unbalanced ')' in Nyquist code".to_string()),
        Token::Quote => Ok(Expr::Quote(Box::new(parse_expr(tokens, pos)?))),
        Token::FunctionQuote => Ok(Expr::List(vec![
            Expr::Symbol("function".to_string()),
            parse_expr(tokens, pos)?,
        ])),
        Token::Str(s) => Ok(Expr::Str(s)),
        Token::Atom(a) => Ok(match parse_number(&a) {
            Some(n) => Expr::Number(n),
            None => Expr::Symbol(a.to_ascii_lowercase()),
        }),
    }
}

fn parse_number(atom: &str) -> Option<f64> {
    // Reject things like "+" / "-" / "1+" that f64 parsing might not accept
    // anyway, and require the atom to look numeric.
    let first = atom.chars().next()?;
    let looks_numeric = first.is_ascii_digit()
        || ((first == '-' || first == '+' || first == '.')
            && atom.chars().nth(1).is_some_and(|c| c.is_ascii_digit()));
    if !looks_numeric {
        return None;
    }
    atom.parse::<f64>().ok()
}

// ---------------------------------------------------------------------------
// Interpreter
// ---------------------------------------------------------------------------

struct Scope {
    vars: HashMap<String, Value>,
    parent: Option<Rc<Scope>>,
}

impl Scope {
    fn root() -> Rc<Self> {
        Rc::new(Self {
            vars: HashMap::new(),
            parent: None,
        })
    }
    fn child(parent: &Rc<Self>, vars: HashMap<String, Value>) -> Rc<Self> {
        Rc::new(Self {
            vars,
            parent: Some(parent.clone()),
        })
    }
    fn lookup(&self, name: &str) -> Option<Value> {
        self.vars
            .get(name)
            .cloned()
            .or_else(|| self.parent.as_ref().and_then(|p| p.lookup(name)))
    }
}

#[derive(Clone)]
struct Closure {
    params: Vec<String>,
    body: Vec<Expr>,
    env: Rc<Scope>,
}

/// The subset Nyquist interpreter. One instance = one plug-in run.
pub struct Interpreter {
    sample_rate: u32,
    globals: HashMap<String, Value>,
    functions: HashMap<String, Closure>,
    noise_state: u64,
    depth: usize,
    /// Text produced by `(format t ...)` / `(print ...)`.
    pub output: String,
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new(44_100)
    }
}

impl Interpreter {
    pub fn new(sample_rate: u32) -> Self {
        let mut globals = HashMap::new();
        globals.insert("t".to_string(), Value::Bool(true));
        globals.insert("nil".to_string(), Value::Nil);
        globals.insert(
            "*sound-srate*".to_string(),
            Value::Number(sample_rate as f64),
        );
        globals.insert(
            "*control-srate*".to_string(),
            Value::Number(sample_rate as f64),
        );
        globals.insert("*track*".to_string(), Value::Nil);
        globals.insert("*selection*".to_string(), Value::Nil);
        globals.insert("pi".to_string(), Value::Number(std::f64::consts::PI));
        Self {
            sample_rate,
            globals,
            functions: HashMap::new(),
            // Fixed seed: (noise) is deterministic across runs.
            noise_state: 0x9E37_79B9_7F4A_7C15,
            depth: 0,
            output: String::new(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Bind a global variable (control values, `*track*`, ...).
    pub fn set_global(&mut self, name: &str, value: Value) {
        self.globals.insert(name.to_ascii_lowercase(), value);
    }

    pub fn get_global(&self, name: &str) -> Option<Value> {
        self.globals.get(&name.to_ascii_lowercase()).cloned()
    }

    /// Evaluate a sequence of top-level forms; returns the last value.
    pub fn eval_str(&mut self, code: &str) -> Result<Value, String> {
        let exprs = parse_all(code)?;
        let scope = Scope::root();
        let mut last = Value::Nil;
        for expr in &exprs {
            last = self.eval(expr, &scope)?;
        }
        Ok(last)
    }

    fn lookup(&self, scope: &Rc<Scope>, name: &str) -> Option<Value> {
        scope
            .lookup(name)
            .or_else(|| self.globals.get(name).cloned())
    }

    fn eval(&mut self, expr: &Expr, scope: &Rc<Scope>) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > MAX_EVAL_DEPTH {
            self.depth -= 1;
            return Err(format!(
                "Nyquist evaluation recursion limit ({MAX_EVAL_DEPTH}) exceeded"
            ));
        }
        let result = self.eval_inner(expr, scope);
        self.depth -= 1;
        result
    }

    fn eval_body(&mut self, body: &[Expr], scope: &Rc<Scope>) -> Result<Value, String> {
        let mut last = Value::Nil;
        for expr in body {
            last = self.eval(expr, scope)?;
        }
        Ok(last)
    }

    fn eval_inner(&mut self, expr: &Expr, scope: &Rc<Scope>) -> Result<Value, String> {
        match expr {
            Expr::Number(n) => Ok(Value::Number(*n)),
            Expr::Str(s) => Ok(Value::Str(s.clone())),
            Expr::Symbol(name) => self
                .lookup(scope, name)
                .ok_or_else(|| format!("Unbound Nyquist variable: {name}")),
            Expr::Quote(inner) => Ok(quote_value(inner)),
            Expr::List(items) => {
                let Some(head) = items.first() else {
                    return Ok(Value::Nil);
                };
                let args = &items[1..];
                if let Expr::Symbol(name) = head {
                    match name.as_str() {
                        "quote" => {
                            return args
                                .first()
                                .map(quote_value)
                                .ok_or_else(|| "quote needs an argument".to_string())
                        }
                        "function" => {
                            return match args.first() {
                                Some(Expr::Symbol(n)) => Ok(Value::Function(n.clone())),
                                Some(other) => self.eval(other, scope),
                                None => Err("function needs an argument".to_string()),
                            }
                        }
                        "if" => {
                            let cond = self.eval(&args[0], scope)?;
                            if cond.is_truthy() {
                                return self.eval(&args[1], scope);
                            }
                            return match args.get(2) {
                                Some(e) => self.eval(e, scope),
                                None => Ok(Value::Nil),
                            };
                        }
                        "when" => {
                            let cond = self.eval(&args[0], scope)?;
                            return if cond.is_truthy() {
                                self.eval_body(&args[1..], scope)
                            } else {
                                Ok(Value::Nil)
                            };
                        }
                        "unless" => {
                            let cond = self.eval(&args[0], scope)?;
                            return if cond.is_truthy() {
                                Ok(Value::Nil)
                            } else {
                                self.eval_body(&args[1..], scope)
                            };
                        }
                        "progn" => return self.eval_body(args, scope),
                        "cond" => {
                            for clause in args {
                                if let Expr::List(parts) = clause {
                                    if parts.is_empty() {
                                        continue;
                                    }
                                    let cond = self.eval(&parts[0], scope)?;
                                    if cond.is_truthy() {
                                        return if parts.len() > 1 {
                                            self.eval_body(&parts[1..], scope)
                                        } else {
                                            Ok(cond)
                                        };
                                    }
                                }
                            }
                            return Ok(Value::Nil);
                        }
                        "and" => {
                            let mut last = Value::Bool(true);
                            for a in args {
                                last = self.eval(a, scope)?;
                                if !last.is_truthy() {
                                    return Ok(Value::Nil);
                                }
                            }
                            return Ok(last);
                        }
                        "or" => {
                            for a in args {
                                let v = self.eval(a, scope)?;
                                if v.is_truthy() {
                                    return Ok(v);
                                }
                            }
                            return Ok(Value::Nil);
                        }
                        "let" | "let*" => {
                            let sequential = name == "let*";
                            let bindings = match args.first() {
                                Some(Expr::List(b)) => b.clone(),
                                _ => return Err(format!("{name} needs a binding list")),
                            };
                            let mut vars: HashMap<String, Value> = HashMap::new();
                            for binding in &bindings {
                                let (var, init) = match binding {
                                    Expr::Symbol(v) => (v.clone(), None),
                                    Expr::List(pair) if pair.len() >= 2 => match &pair[0] {
                                        Expr::Symbol(v) => (v.clone(), Some(pair[1].clone())),
                                        _ => return Err("Bad let binding".to_string()),
                                    },
                                    _ => return Err("Bad let binding".to_string()),
                                };
                                let value = match init {
                                    Some(e) => {
                                        if sequential {
                                            let inner = Scope::child(scope, vars.clone());
                                            self.eval(&e, &inner)?
                                        } else {
                                            self.eval(&e, scope)?
                                        }
                                    }
                                    None => Value::Nil,
                                };
                                vars.insert(var, value);
                            }
                            let inner = Scope::child(scope, vars);
                            return self.eval_body(&args[1..], &inner);
                        }
                        "setq" => {
                            if args.len() % 2 != 0 {
                                return Err("setq needs variable/value pairs".to_string());
                            }
                            let mut last = Value::Nil;
                            for pair in args.chunks(2) {
                                let var = match &pair[0] {
                                    Expr::Symbol(v) => v.clone(),
                                    _ => return Err("setq target must be a symbol".to_string()),
                                };
                                last = self.eval(&pair[1], scope)?;
                                self.globals.insert(var, last.clone());
                            }
                            return Ok(last);
                        }
                        "defun" => {
                            let fname = match args.first() {
                                Some(Expr::Symbol(n)) => n.clone(),
                                _ => return Err("defun needs a name".to_string()),
                            };
                            let params = parse_params(args.get(1))?;
                            self.functions.insert(
                                fname.clone(),
                                Closure {
                                    params,
                                    body: args[2..].to_vec(),
                                    env: scope.clone(),
                                },
                            );
                            return Ok(Value::Symbol(fname));
                        }
                        "lambda" => {
                            let params = parse_params(args.first())?;
                            // Anonymous closures are registered under a
                            // generated name so Value stays simple.
                            let fname = format!("lambda-{}", self.functions.len());
                            self.functions.insert(
                                fname.clone(),
                                Closure {
                                    params,
                                    body: args[1..].to_vec(),
                                    env: scope.clone(),
                                },
                            );
                            return Ok(Value::Function(fname));
                        }
                        "dotimes" => {
                            let (var, count_expr) = match args.first() {
                                Some(Expr::List(spec)) if spec.len() >= 2 => match &spec[0] {
                                    Expr::Symbol(v) => (v.clone(), spec[1].clone()),
                                    _ => return Err("Bad dotimes spec".to_string()),
                                },
                                _ => return Err("dotimes needs (var count)".to_string()),
                            };
                            let count = self
                                .eval(&count_expr, scope)?
                                .as_number()
                                .ok_or("dotimes count must be a number")?
                                as i64;
                            let mut last = Value::Nil;
                            for i in 0..count.max(0) {
                                let mut vars = HashMap::new();
                                vars.insert(var.clone(), Value::Number(i as f64));
                                let inner = Scope::child(scope, vars);
                                last = self.eval_body(&args[1..], &inner)?;
                            }
                            return Ok(last);
                        }
                        _ => {}
                    }
                    // Ordinary call: evaluate arguments, then dispatch.
                    let mut values = Vec::with_capacity(args.len());
                    for a in args {
                        values.push(self.eval(a, scope)?);
                    }
                    return self.call(name, values);
                }
                // ((lambda ...) args...) or a function-valued expression.
                let func = self.eval(head, scope)?;
                let mut values = Vec::with_capacity(args.len());
                for a in args {
                    values.push(self.eval(a, scope)?);
                }
                match func {
                    Value::Function(name) => self.call(&name, values),
                    other => Err(format!("Not a function: {}", other.display())),
                }
            }
        }
    }

    fn call(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        if let Some(closure) = self.functions.get(name).cloned() {
            if args.len() != closure.params.len() {
                return Err(format!(
                    "{name} expects {} argument(s), got {}",
                    closure.params.len(),
                    args.len()
                ));
            }
            let vars: HashMap<String, Value> = closure.params.iter().cloned().zip(args).collect();
            let scope = Scope::child(&closure.env, vars);
            return self.eval_body(&closure.body, &scope);
        }
        self.builtin(name, &args)
    }

    fn next_noise(&mut self) -> f32 {
        // xorshift64*, deterministic.
        let mut x = self.noise_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.noise_state = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((v >> 40) as f64 / (1u64 << 24) as f64 * 2.0 - 1.0) as f32
    }

    fn frames_for(&self, dur_sec: f64) -> Result<usize, String> {
        if !dur_sec.is_finite() || dur_sec < 0.0 {
            return Err(format!("Invalid sound duration: {dur_sec}"));
        }
        let frames = (dur_sec * self.sample_rate as f64).round() as usize;
        if frames > MAX_SOUND_FRAMES {
            return Err(format!(
                "Sound of {frames} frames exceeds the {MAX_SOUND_FRAMES}-frame limit"
            ));
        }
        Ok(frames)
    }

    fn builtin(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        let num = |i: usize| -> Result<f64, String> {
            args.get(i)
                .and_then(|v| v.as_number())
                .ok_or_else(|| format!("{name}: argument {} must be a number", i + 1))
        };
        let sound = |i: usize| -> Result<Sound, String> {
            args.get(i)
                .and_then(|v| v.as_sound().cloned())
                .ok_or_else(|| format!("{name}: argument {} must be a sound", i + 1))
        };
        match name {
            // --- arithmetic (sound-aware for + - *) ---
            "+" => {
                if args.iter().any(|a| a.as_sound().is_some()) {
                    let mut acc: Option<Sound> = None;
                    for a in args {
                        let s = to_sound(a, self.sample_rate)?;
                        acc = Some(match acc {
                            None => s,
                            Some(prev) => mix_sounds(&prev, &s, 1.0),
                        });
                    }
                    Ok(Value::Sound(
                        acc.unwrap_or_else(|| Sound::silence(0, 1, self.sample_rate)),
                    ))
                } else {
                    Ok(Value::Number(
                        args.iter().filter_map(|a| a.as_number()).sum(),
                    ))
                }
            }
            "-" => {
                if args.iter().any(|a| a.as_sound().is_some()) {
                    if args.is_empty() {
                        return Err("- needs at least one argument".to_string());
                    }
                    let mut acc = to_sound(&args[0], self.sample_rate)?;
                    if args.len() == 1 {
                        for ch in &mut acc.channels {
                            for s in ch.iter_mut() {
                                *s = -*s;
                            }
                        }
                        return Ok(Value::Sound(acc));
                    }
                    for a in &args[1..] {
                        let s = to_sound(a, self.sample_rate)?;
                        acc = mix_sounds(&acc, &s, -1.0);
                    }
                    Ok(Value::Sound(acc))
                } else if args.len() == 1 {
                    Ok(Value::Number(-num(0)?))
                } else {
                    let mut acc = num(0)?;
                    for i in 1..args.len() {
                        acc -= num(i)?;
                    }
                    Ok(Value::Number(acc))
                }
            }
            "*" | "mult" | "snd-mult" => {
                if args.iter().any(|a| a.as_sound().is_some()) {
                    let mut acc: Option<Sound> = None;
                    for a in args {
                        acc = Some(match (acc, a) {
                            (None, Value::Sound(s)) => s.clone(),
                            (None, other) => {
                                let n = other
                                    .as_number()
                                    .ok_or_else(|| format!("{name}: bad operand"))?;
                                // Leading number: keep as 1-frame constant
                                // sound; multiply_sounds broadcasts it.
                                Sound::mono(vec![n as f32], self.sample_rate)
                            }
                            (Some(prev), Value::Sound(s)) => multiply_sounds(&prev, s),
                            (Some(prev), other) => {
                                let n = other
                                    .as_number()
                                    .ok_or_else(|| format!("{name}: bad operand"))?;
                                scale_sound(prev, n as f32)
                            }
                        });
                    }
                    Ok(Value::Sound(acc.unwrap_or_else(|| {
                        Sound::mono(vec![1.0], self.sample_rate)
                    })))
                } else {
                    let mut acc = 1.0;
                    for i in 0..args.len() {
                        acc *= num(i)?;
                    }
                    Ok(Value::Number(acc))
                }
            }
            "/" => {
                if args.is_empty() {
                    return Err("/ needs at least one argument".to_string());
                }
                if args.len() == 1 {
                    return Ok(Value::Number(1.0 / num(0)?));
                }
                let mut acc = num(0)?;
                for i in 1..args.len() {
                    let d = num(i)?;
                    if d == 0.0 {
                        return Err("Division by zero".to_string());
                    }
                    acc /= d;
                }
                Ok(Value::Number(acc))
            }
            "mod" => Ok(Value::Number(num(0)?.rem_euclid(num(1)?))),
            "rem" => Ok(Value::Number(num(0)? % num(1)?)),
            "min" => Ok(Value::Number(
                args.iter()
                    .filter_map(|a| a.as_number())
                    .fold(f64::INFINITY, f64::min),
            )),
            "max" => Ok(Value::Number(
                args.iter()
                    .filter_map(|a| a.as_number())
                    .fold(f64::NEG_INFINITY, f64::max),
            )),
            "abs" => match args.first() {
                Some(Value::Sound(s)) => {
                    let mut s = s.clone();
                    for ch in &mut s.channels {
                        for v in ch.iter_mut() {
                            *v = v.abs();
                        }
                    }
                    Ok(Value::Sound(s))
                }
                _ => Ok(Value::Number(num(0)?.abs())),
            },
            "sqrt" => Ok(Value::Number(num(0)?.sqrt())),
            "sin" => Ok(Value::Number(num(0)?.sin())),
            "cos" => Ok(Value::Number(num(0)?.cos())),
            "tan" => Ok(Value::Number(num(0)?.tan())),
            "exp" => Ok(Value::Number(num(0)?.exp())),
            "log" => Ok(Value::Number(if args.len() > 1 {
                num(0)?.log(num(1)?)
            } else {
                num(0)?.ln()
            })),
            "expt" => Ok(Value::Number(num(0)?.powf(num(1)?))),
            "floor" => Ok(Value::Number(num(0)?.floor())),
            "ceiling" => Ok(Value::Number(num(0)?.ceil())),
            "round" => Ok(Value::Number(num(0)?.round())),
            "truncate" => Ok(Value::Number(num(0)?.trunc())),
            "float" => Ok(Value::Number(num(0)?)),
            "1+" => Ok(Value::Number(num(0)? + 1.0)),
            "1-" => Ok(Value::Number(num(0)? - 1.0)),
            "=" | "/=" | "<" | ">" | "<=" | ">=" => {
                let mut ok = true;
                for w in args.windows(2) {
                    let (a, b) = (
                        w[0].as_number().ok_or("comparison needs numbers")?,
                        w[1].as_number().ok_or("comparison needs numbers")?,
                    );
                    ok &= match name {
                        "=" => a == b,
                        "/=" => a != b,
                        "<" => a < b,
                        ">" => a > b,
                        "<=" => a <= b,
                        _ => a >= b,
                    };
                }
                Ok(if ok { Value::Bool(true) } else { Value::Nil })
            }
            "zerop" => Ok(bool_value(num(0)? == 0.0)),
            "plusp" => Ok(bool_value(num(0)? > 0.0)),
            "minusp" => Ok(bool_value(num(0)? < 0.0)),
            "not" | "null" => Ok(bool_value(
                !args.first().map(|v| v.is_truthy()).unwrap_or(false),
            )),
            "eq" | "equal" => Ok(bool_value(values_equal(
                args.first().unwrap_or(&Value::Nil),
                args.get(1).unwrap_or(&Value::Nil),
            ))),
            // --- lists ---
            "list" => Ok(Value::List(args.to_vec())),
            "cons" => {
                let mut items = vec![args.first().cloned().unwrap_or(Value::Nil)];
                match args.get(1) {
                    Some(Value::List(rest)) => items.extend(rest.iter().cloned()),
                    Some(other) => items.push(other.clone()),
                    None => {}
                }
                Ok(Value::List(items))
            }
            "car" | "first" => Ok(match args.first() {
                Some(Value::List(items)) => items.first().cloned().unwrap_or(Value::Nil),
                _ => Value::Nil,
            }),
            "cdr" | "rest" => Ok(match args.first() {
                Some(Value::List(items)) if items.len() > 1 => Value::List(items[1..].to_vec()),
                _ => Value::Nil,
            }),
            "length" => Ok(Value::Number(match args.first() {
                Some(Value::List(items)) => items.len() as f64,
                Some(Value::Str(s)) => s.chars().count() as f64,
                Some(Value::Sound(s)) => s.frames() as f64,
                _ => 0.0,
            })),
            "nth" => {
                let idx = num(0)? as i64;
                Ok(match args.get(1) {
                    Some(Value::List(items)) if idx >= 0 => {
                        items.get(idx as usize).cloned().unwrap_or(Value::Nil)
                    }
                    _ => Value::Nil,
                })
            }
            "append" => {
                let mut items = Vec::new();
                for a in args {
                    if let Value::List(l) = a {
                        items.extend(l.iter().cloned());
                    }
                }
                Ok(Value::List(items))
            }
            "reverse" => Ok(match args.first() {
                Some(Value::List(items)) => Value::List(items.iter().rev().cloned().collect()),
                _ => Value::Nil,
            }),
            // --- output ---
            "print" => {
                let v = args.first().cloned().unwrap_or(Value::Nil);
                self.output.push_str(&v.display());
                self.output.push('\n');
                Ok(v)
            }
            "format" => {
                // (format nil "fmt" args...) -> string; (format t ...) -> t
                let dest = args.first().cloned().unwrap_or(Value::Nil);
                let fmt_str = match args.get(1) {
                    Some(Value::Str(s)) => s.clone(),
                    _ => return Err("format needs a format string".to_string()),
                };
                let rendered = render_format(&fmt_str, &args[2..]);
                if dest.is_truthy() {
                    self.output.push_str(&rendered);
                    Ok(Value::Bool(true))
                } else {
                    Ok(Value::Str(rendered))
                }
            }
            "error" => Err(args
                .first()
                .map(|v| v.display())
                .unwrap_or_else(|| "Nyquist error".to_string())),
            // --- audio generators ---
            "osc" | "hzosc" => {
                let freq = num(0)?;
                let dur = if args.len() > 1 { num(1)? } else { 1.0 };
                // A third wavetable argument is accepted and ignored
                // (sine only in this subset).
                let frames = self.frames_for(dur)?;
                let sr = self.sample_rate as f64;
                let samples: Vec<f32> = (0..frames)
                    .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / sr).sin() as f32)
                    .collect();
                Ok(Value::Sound(Sound::mono(samples, self.sample_rate)))
            }
            "noise" => {
                let dur = if args.is_empty() { 1.0 } else { num(0)? };
                let frames = self.frames_for(dur)?;
                let samples: Vec<f32> = (0..frames).map(|_| self.next_noise()).collect();
                Ok(Value::Sound(Sound::mono(samples, self.sample_rate)))
            }
            "env" => {
                // (env attack decay sustain-level release peak duration)
                let attack = num(0)?.max(0.0);
                let decay = num(1)?.max(0.0);
                let sustain = num(2)?;
                let release = num(3)?.max(0.0);
                let peak = if args.len() > 4 { num(4)? } else { 1.0 };
                let dur = if args.len() > 5 {
                    num(5)?
                } else {
                    attack + decay + release
                };
                let frames = self.frames_for(dur)?;
                let sr = self.sample_rate as f64;
                let samples: Vec<f32> = (0..frames)
                    .map(|i| {
                        let t = i as f64 / sr;
                        let level = if t < attack {
                            if attack > 0.0 {
                                peak * t / attack
                            } else {
                                peak
                            }
                        } else if t < attack + decay {
                            let f = if decay > 0.0 {
                                (t - attack) / decay
                            } else {
                                1.0
                            };
                            peak + (sustain * peak - peak) * f
                        } else if t < dur - release {
                            sustain * peak
                        } else if release > 0.0 {
                            sustain * peak * ((dur - t) / release).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        level as f32
                    })
                    .collect();
                Ok(Value::Sound(Sound::mono(samples, self.sample_rate)))
            }
            "pwl" | "pwlv" => {
                // (pwl t1 l1 t2 l2 ... [dur]) breakpoints; times in seconds.
                let nums: Result<Vec<f64>, String> = (0..args.len()).map(&num).collect();
                let nums = nums?;
                if nums.len() < 2 {
                    return Err("pwl needs at least one time/level pair".to_string());
                }
                let pairs = nums.len() / 2;
                let dur = if nums.len() % 2 == 1 {
                    nums[nums.len() - 1]
                } else {
                    nums[(pairs - 1) * 2]
                };
                let frames = self.frames_for(dur)?;
                let sr = self.sample_rate as f64;
                let samples: Vec<f32> = (0..frames)
                    .map(|i| {
                        let t = i as f64 / sr;
                        let mut level = nums[1];
                        for p in 0..pairs {
                            let (pt, pl) = (nums[p * 2], nums[p * 2 + 1]);
                            if t <= pt {
                                if p == 0 {
                                    level = pl;
                                } else {
                                    let (qt, ql) = (nums[(p - 1) * 2], nums[(p - 1) * 2 + 1]);
                                    let f = if pt > qt { (t - qt) / (pt - qt) } else { 1.0 };
                                    level = ql + (pl - ql) * f;
                                }
                                break;
                            }
                            level = pl;
                        }
                        level as f32
                    })
                    .collect();
                Ok(Value::Sound(Sound::mono(samples, self.sample_rate)))
            }
            // --- audio processing ---
            "scale" => {
                // (scale factor sound); also tolerate (scale sound factor).
                match (args.first(), args.get(1)) {
                    (Some(Value::Number(n)), Some(Value::Sound(s))) => {
                        Ok(Value::Sound(scale_sound(s.clone(), *n as f32)))
                    }
                    (Some(Value::Sound(s)), Some(Value::Number(n))) => {
                        Ok(Value::Sound(scale_sound(s.clone(), *n as f32)))
                    }
                    _ => Err("scale needs (scale factor sound)".to_string()),
                }
            }
            "sum" | "sim" => {
                let mut acc: Option<Sound> = None;
                for a in args {
                    let s = to_sound(a, self.sample_rate)?;
                    acc = Some(match acc {
                        None => s,
                        Some(prev) => mix_sounds(&prev, &s, 1.0),
                    });
                }
                Ok(Value::Sound(
                    acc.unwrap_or_else(|| Sound::silence(0, 1, self.sample_rate)),
                ))
            }
            "seq" => {
                let mut channels: Vec<Vec<f32>> = Vec::new();
                for a in args {
                    let s = to_sound(a, self.sample_rate)?;
                    if channels.is_empty() {
                        channels = vec![Vec::new(); s.channel_count().max(1)];
                    }
                    for (i, out) in channels.iter_mut().enumerate() {
                        let src = s.channels.get(i).or_else(|| s.channels.first());
                        if let Some(src) = src {
                            out.extend_from_slice(src);
                        }
                    }
                    if channels[0].len() > MAX_SOUND_FRAMES {
                        return Err("seq result exceeds the frame limit".to_string());
                    }
                }
                Ok(Value::Sound(
                    Sound {
                        channels,
                        sample_rate: self.sample_rate,
                    }
                    .normalized(),
                ))
            }
            "lp" | "hp" => {
                let mut s = sound(0)?;
                let cutoff = num(1)?.clamp(1.0, self.sample_rate as f64 / 2.0);
                // One-pole coefficient.
                let x = (-2.0 * std::f64::consts::PI * cutoff / s.sample_rate as f64).exp();
                for ch in &mut s.channels {
                    let mut prev_in = 0.0f64;
                    let mut prev_out = 0.0f64;
                    for v in ch.iter_mut() {
                        let input = *v as f64;
                        let out = if name == "lp" {
                            (1.0 - x) * input + x * prev_out
                        } else {
                            x * (prev_out + input - prev_in)
                        };
                        prev_in = input;
                        prev_out = out;
                        *v = out as f32;
                    }
                }
                Ok(Value::Sound(s))
            }
            "extract-abs" => {
                let start = num(0)?.max(0.0);
                let end = num(1)?.max(start);
                let s = sound(2)?;
                let sr = s.sample_rate as f64;
                let from = ((start * sr) as usize).min(s.frames());
                let to = ((end * sr) as usize).min(s.frames());
                let channels = s
                    .channels
                    .iter()
                    .map(|c| c[from..to.max(from)].to_vec())
                    .collect();
                Ok(Value::Sound(Sound {
                    channels,
                    sample_rate: s.sample_rate,
                }))
            }
            // --- sound introspection ---
            "snd-length" => Ok(Value::Number(sound(0)?.frames() as f64)),
            "snd-duration" => Ok(Value::Number(sound(0)?.duration_sec())),
            "snd-srate" => Ok(Value::Number(sound(0)?.sample_rate as f64)),
            "snd-channels" => Ok(Value::Number(sound(0)?.channel_count() as f64)),
            "sref" => {
                let s = sound(0)?;
                let index = num(1)? as i64;
                let channel = if args.len() > 2 { num(2)? as usize } else { 0 };
                let value = if index < 0 {
                    0.0
                } else {
                    s.channels
                        .get(channel)
                        .and_then(|c| c.get(index as usize))
                        .copied()
                        .unwrap_or(0.0)
                };
                Ok(Value::Number(value as f64))
            }
            "get-duration" => {
                let dur = match self.globals.get("*track*") {
                    Some(Value::Sound(s)) => s.duration_sec(),
                    _ => 1.0,
                };
                Ok(Value::Number(dur))
            }
            other => Err(format!(
                "Unsupported Nyquist function in this subset: {other}"
            )),
        }
    }
}

fn bool_value(b: bool) -> Value {
    if b {
        Value::Bool(true)
    } else {
        Value::Nil
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::Nil, Value::Nil) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| values_equal(p, q))
        }
        _ => false,
    }
}

fn parse_params(expr: Option<&Expr>) -> Result<Vec<String>, String> {
    match expr {
        Some(Expr::List(items)) => items
            .iter()
            .map(|i| match i {
                Expr::Symbol(s) if !s.starts_with('&') => Ok(s.clone()),
                Expr::Symbol(s) => Err(format!(
                    "Parameter lists with {s} are not supported in this subset"
                )),
                _ => Err("Parameter must be a symbol".to_string()),
            })
            .collect(),
        _ => Err("Expected a parameter list".to_string()),
    }
}

fn quote_value(expr: &Expr) -> Value {
    match expr {
        Expr::Number(n) => Value::Number(*n),
        Expr::Str(s) => Value::Str(s.clone()),
        Expr::Symbol(s) => {
            if s == "nil" {
                Value::Nil
            } else if s == "t" {
                Value::Bool(true)
            } else {
                Value::Symbol(s.clone())
            }
        }
        Expr::List(items) => Value::List(items.iter().map(quote_value).collect()),
        Expr::Quote(inner) => quote_value(inner),
    }
}

fn render_format(fmt_str: &str, args: &[Value]) -> String {
    let mut out = String::new();
    let mut chars = fmt_str.chars().peekable();
    let mut arg_iter = args.iter();
    while let Some(c) = chars.next() {
        if c == '~' {
            match chars.next() {
                Some('%') => out.push('\n'),
                Some('~') => out.push('~'),
                Some('a') | Some('A') | Some('s') | Some('S') => {
                    if let Some(v) = arg_iter.next() {
                        out.push_str(&v.display());
                    }
                }
                Some(other) => {
                    out.push('~');
                    out.push(other);
                }
                None => out.push('~'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Coerce a value to a sound: numbers become a 1-frame constant sound
/// (broadcast by the mixing helpers), sounds pass through.
fn to_sound(value: &Value, sample_rate: u32) -> Result<Sound, String> {
    match value {
        Value::Sound(s) => Ok(s.clone()),
        Value::Number(n) => Ok(Sound::mono(vec![*n as f32], sample_rate)),
        other => Err(format!("Expected a sound, got {}", other.display())),
    }
}

fn broadcast_channel(sound: &Sound, channel: usize, frames: usize) -> Vec<f32> {
    let src = sound
        .channels
        .get(channel)
        .or_else(|| sound.channels.first());
    match src {
        None => vec![0.0; frames],
        Some(src) if src.len() == 1 && frames > 1 => vec![src[0]; frames],
        Some(src) => {
            let mut out = vec![0.0; frames];
            let n = src.len().min(frames);
            out[..n].copy_from_slice(&src[..n]);
            out
        }
    }
}

fn mix_sounds(a: &Sound, b: &Sound, sign: f32) -> Sound {
    let frames = a.frames().max(b.frames());
    let channels = a.channel_count().max(b.channel_count()).max(1);
    let out = (0..channels)
        .map(|c| {
            let ca = broadcast_channel(a, c, frames);
            let cb = broadcast_channel(b, c, frames);
            ca.iter()
                .zip(&cb)
                .map(|(x, y)| x + sign * y)
                .collect::<Vec<f32>>()
        })
        .collect();
    Sound {
        channels: out,
        sample_rate: a.sample_rate,
    }
}

fn multiply_sounds(a: &Sound, b: &Sound) -> Sound {
    // A 1-frame constant broadcasts over the other sound's length.
    let frames = if a.frames() == 1 {
        b.frames()
    } else if b.frames() == 1 {
        a.frames()
    } else {
        a.frames().max(b.frames())
    };
    let channels = a.channel_count().max(b.channel_count()).max(1);
    let out = (0..channels)
        .map(|c| {
            let ca = broadcast_channel(a, c, frames);
            let cb = broadcast_channel(b, c, frames);
            ca.iter().zip(&cb).map(|(x, y)| x * y).collect::<Vec<f32>>()
        })
        .collect();
    Sound {
        channels: out,
        sample_rate: if a.frames() == 1 {
            b.sample_rate
        } else {
            a.sample_rate
        },
    }
}

fn scale_sound(mut sound: Sound, factor: f32) -> Sound {
    for ch in &mut sound.channels {
        for v in ch.iter_mut() {
            *v *= factor;
        }
    }
    sound
}

// ---------------------------------------------------------------------------
// .ny plug-in headers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginType {
    Generate,
    Process,
    Analyze,
    Tool,
}

impl PluginType {
    pub fn as_str(&self) -> &'static str {
        match self {
            PluginType::Generate => "generate",
            PluginType::Process => "process",
            PluginType::Analyze => "analyze",
            PluginType::Tool => "tool",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NyquistControl {
    pub variable: String,
    pub label: String,
    /// `float`, `int`, `choice`, `string`, ... as written in the header.
    pub control_type: String,
    pub units: Option<String>,
    pub default: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// For `choice` controls: the option labels; `default` is the index.
    pub choices: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct NyquistPlugin {
    pub name: String,
    pub plugin_type: PluginType,
    pub version: Option<String>,
    pub author: Option<String>,
    pub action: Option<String>,
    pub controls: Vec<NyquistControl>,
    /// The plug-in body (header comment lines removed).
    pub code: String,
}

/// Result of running a plug-in (or a bare Nyquist program).
#[derive(Clone, Debug)]
pub enum NyquistResult {
    Sound(Sound),
    Text(String),
    Number(f64),
    None,
}

fn header_tokens(line: &str) -> Vec<String> {
    // Split respecting double quotes; quotes are stripped.
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    for c in line.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    out.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        out.push(current);
    }
    out
}

fn parse_control(tokens: &[String]) -> Option<NyquistControl> {
    // ;control var "Label" type ["units"] default [min max]
    // ;control var "Label" choice "A,B,C" default-index
    if tokens.len() < 4 {
        return None;
    }
    let variable = tokens[0].to_ascii_lowercase();
    let label = tokens[1].clone();
    let control_type = tokens[2].to_ascii_lowercase();
    let rest = &tokens[3..];
    if control_type == "choice" {
        let choices: Vec<String> = rest
            .first()
            .map(|s| s.split(',').map(|c| c.trim().to_string()).collect())
            .unwrap_or_default();
        let default = rest
            .get(1)
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        return Some(NyquistControl {
            variable,
            label,
            control_type,
            units: None,
            default,
            min: Some(0.0),
            max: Some(choices.len().saturating_sub(1) as f64),
            choices,
        });
    }
    // Units are present iff the next token is not a number.
    let (units, numbers) = match rest.first() {
        Some(first) if first.parse::<f64>().is_err() => (Some(first.clone()), &rest[1..]),
        _ => (None, rest),
    };
    let parse = |i: usize| numbers.get(i).and_then(|s| s.parse::<f64>().ok());
    Some(NyquistControl {
        variable,
        label,
        control_type,
        units,
        default: parse(0).unwrap_or(0.0),
        min: parse(1),
        max: parse(2),
        choices: Vec::new(),
    })
}

/// Parse a `.ny` plug-in file's header and body.
///
/// Errors if the file does not declare `;nyquist plug-in`.
pub fn parse_plugin(source: &str) -> Result<NyquistPlugin, String> {
    let mut is_plugin = false;
    let mut name = String::from("Unnamed Nyquist Plug-in");
    let mut plugin_type = PluginType::Process;
    let mut version = None;
    let mut author = None;
    let mut action = None;
    let mut controls = Vec::new();
    let mut code_lines: Vec<&str> = Vec::new();

    for line in source.lines() {
        let trimmed = line.trim_start();
        if let Some(header) = trimmed.strip_prefix(';') {
            let header = header.trim_start_matches(';').trim();
            let tokens = header_tokens(header);
            match tokens.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("nyquist") => {
                    if tokens.get(1).map(|s| s.to_ascii_lowercase()).as_deref() == Some("plug-in") {
                        is_plugin = true;
                    }
                    continue;
                }
                Some("version") => {
                    version = tokens.get(1).cloned();
                    continue;
                }
                Some("type") => {
                    plugin_type = match tokens.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                        Some("generate") => PluginType::Generate,
                        Some("analyze") => PluginType::Analyze,
                        Some("tool") => PluginType::Tool,
                        _ => PluginType::Process,
                    };
                    continue;
                }
                Some("name") => {
                    if let Some(n) = tokens.get(1) {
                        name = n.clone();
                    }
                    continue;
                }
                Some("action") => {
                    action = tokens.get(1).cloned();
                    continue;
                }
                Some("author") => {
                    author = tokens.get(1).cloned();
                    continue;
                }
                Some("control") => {
                    if let Some(control) = parse_control(&tokens[1..]) {
                        controls.push(control);
                    }
                    continue;
                }
                Some("copyright") | Some("release") | Some("debugbutton") => continue,
                _ => {}
            }
        }
        code_lines.push(line);
    }

    if !is_plugin {
        return Err("Not a Nyquist plug-in (missing ';nyquist plug-in' header)".to_string());
    }
    Ok(NyquistPlugin {
        name,
        plugin_type,
        version,
        author,
        action,
        controls,
        code: code_lines.join("\n"),
    })
}

/// Run a parsed plug-in.
///
/// `control_values` overrides control defaults by variable name; values are
/// clamped to each control's declared min/max. `input` becomes `*track*`
/// (required in spirit for process/analyze plug-ins; `None` binds `nil`).
/// `selection` is `(start_sec, end_sec)` bound to `*selection*`.
pub fn run_plugin(
    plugin: &NyquistPlugin,
    control_values: &[(String, f64)],
    input: Option<Sound>,
    selection: Option<(f64, f64)>,
    sample_rate: u32,
) -> Result<NyquistResult, String> {
    let mut interp = Interpreter::new(sample_rate);
    for control in &plugin.controls {
        let mut value = control_values
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&control.variable))
            .map(|(_, v)| *v)
            .unwrap_or(control.default);
        if let Some(min) = control.min {
            value = value.max(min);
        }
        if let Some(max) = control.max {
            value = value.min(max);
        }
        interp.set_global(&control.variable, Value::Number(value));
    }
    if let Some(sound) = input {
        interp.set_global("*track*", Value::Sound(sound));
    }
    if let Some((start, end)) = selection {
        interp.set_global(
            "*selection*",
            Value::List(vec![Value::Number(start), Value::Number(end)]),
        );
    }
    let value = interp.eval_str(&plugin.code)?;
    Ok(result_of(value, &interp.output))
}

/// Run bare Nyquist code (no plug-in header) with an optional input sound.
pub fn run_nyquist(
    code: &str,
    input: Option<Sound>,
    sample_rate: u32,
) -> Result<NyquistResult, String> {
    let mut interp = Interpreter::new(sample_rate);
    if let Some(sound) = input {
        interp.set_global("*track*", Value::Sound(sound));
    }
    let value = interp.eval_str(code)?;
    Ok(result_of(value, &interp.output))
}

fn result_of(value: Value, output: &str) -> NyquistResult {
    match value {
        Value::Sound(sound) => NyquistResult::Sound(sound.normalized()),
        Value::Str(text) => NyquistResult::Text(text),
        Value::Number(n) => NyquistResult::Number(n),
        Value::Nil | Value::Bool(false) => {
            if output.trim().is_empty() {
                NyquistResult::None
            } else {
                NyquistResult::Text(output.trim_end().to_string())
            }
        }
        other => NyquistResult::Text(other.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(code: &str) -> Value {
        Interpreter::new(44_100).eval_str(code).unwrap()
    }

    fn num(code: &str) -> f64 {
        eval(code).as_number().unwrap()
    }

    #[test]
    fn arithmetic_and_control_flow() {
        assert_eq!(num("(+ 1 2 3)"), 6.0);
        assert_eq!(num("(- 10 1 2)"), 7.0);
        assert_eq!(num("(* 2 3 4)"), 24.0);
        assert_eq!(num("(/ 1 4)"), 0.25);
        assert_eq!(num("(mod 7 3)"), 1.0);
        assert_eq!(num("(if (< 1 2) 10 20)"), 10.0);
        assert_eq!(num("(when t 5)"), 5.0);
        assert!(matches!(eval("(unless t 5)"), Value::Nil));
        assert_eq!(num("(progn 1 2 3)"), 3.0);
        assert_eq!(num("(cond ((= 1 2) 1) (t 2))"), 2.0);
        assert_eq!(num("(let ((x 3) (y 4)) (+ x y))"), 7.0);
        assert_eq!(num("(let* ((x 3) (y (* x 2))) (+ x y))"), 9.0);
        assert_eq!(num("(progn (setq z 8) (* z 2))"), 16.0);
        assert_eq!(num("((lambda (x) (* x x)) 9)"), 81.0);
        assert_eq!(num("(progn (defun square (x) (* x x)) (square 12))"), 144.0);
        assert_eq!(num("(length '(1 2 3))"), 3.0);
        assert_eq!(num("(car '(7 8))"), 7.0);
        assert_eq!(eval("(format nil \"x=~a\" 42)").display(), "x=42");
    }

    #[test]
    fn osc_generates_expected_tone() {
        let v = eval("(osc 441 0.1)");
        let s = v.as_sound().unwrap();
        assert_eq!(s.frames(), 4410);
        assert!(s.peak() > 0.99);
        // 441 Hz over 0.1 s = 44.1 cycles -> ~88 zero crossings.
        let crossings = s.channels[0]
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count();
        assert!((86..=90).contains(&crossings), "crossings={crossings}");
        assert_eq!(num("(snd-length (hzosc 100 0.5))"), 22050.0);
    }

    #[test]
    fn sound_arithmetic_and_filters() {
        let v = eval("(scale 0.5 (osc 100 0.01))");
        assert!((v.as_sound().unwrap().peak() - 0.5).abs() < 0.01);
        let v = eval("(* 2 (osc 100 0.01))");
        assert!((v.as_sound().unwrap().peak() - 2.0).abs() < 0.01);
        let v = eval("(sum (osc 100 0.01) (osc 100 0.01))");
        assert!((v.as_sound().unwrap().peak() - 2.0).abs() < 0.01);
        // One-pole low-pass at 100 Hz strongly attenuates a 10 kHz tone;
        // high-pass at 100 Hz passes it (after settling).
        let lp_peak = eval("(lp (osc 10000 0.1) 100)")
            .as_sound()
            .unwrap()
            .channels[0][4000..]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(lp_peak < 0.05, "lp_peak={lp_peak}");
        let hp_peak = eval("(hp (osc 10000 0.1) 100)")
            .as_sound()
            .unwrap()
            .channels[0][4000..]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(hp_peak > 0.9, "hp_peak={hp_peak}");
        // env: attack to peak 1.0, sustain 0.5.
        let env = eval("(env 0.01 0.01 0.5 0.01 1.0 0.1)");
        let env = env.as_sound().unwrap();
        assert_eq!(env.frames(), 4410);
        assert!(env.peak() > 0.95);
        let mid = env.channels[0][2205];
        assert!((mid - 0.5).abs() < 0.02, "mid={mid}");
        // sref / snd-length minimal accessors.
        assert_eq!(num("(sref (osc 441 0.1) 25)"), {
            let s = eval("(osc 441 0.1)");
            s.as_sound().unwrap().channels[0][25] as f64
        });
    }

    #[test]
    fn noise_is_deterministic() {
        let a = eval("(noise 0.01)");
        let b = eval("(noise 0.01)");
        assert_eq!(
            a.as_sound().unwrap().channels,
            b.as_sound().unwrap().channels
        );
        assert!(a.as_sound().unwrap().peak() <= 1.0);
    }

    const TONE_PLUGIN: &str = "\
;nyquist plug-in
;version 4
;type generate
;name \"Test Tone\"
;action \"Generating tone...\"
;author \"ruAudacity tests\"
;control freq \"Frequency\" float \"Hz\" 440 20 20000
;control dur \"Duration\" float \"seconds\" 1.0 0.1 10
;control wave \"Waveform\" choice \"Sine,Square\" 0

(osc freq dur)
";

    const AMPLIFY_PLUGIN: &str = "\
;nyquist plug-in
;version 4
;type process
;name \"Test Amplify\"
;control gain \"Gain\" float \"dB\" 6 -24 24

(defun db-to-linear (db) (expt 10 (/ db 20)))
(scale (db-to-linear gain) *track*)
";

    #[test]
    fn parses_plugin_headers() {
        let plugin = parse_plugin(TONE_PLUGIN).unwrap();
        assert_eq!(plugin.name, "Test Tone");
        assert_eq!(plugin.plugin_type, PluginType::Generate);
        assert_eq!(plugin.version.as_deref(), Some("4"));
        assert_eq!(plugin.controls.len(), 3);
        let freq = &plugin.controls[0];
        assert_eq!(freq.variable, "freq");
        assert_eq!(freq.label, "Frequency");
        assert_eq!(freq.units.as_deref(), Some("Hz"));
        assert_eq!(freq.default, 440.0);
        assert_eq!(freq.min, Some(20.0));
        assert_eq!(freq.max, Some(20000.0));
        let wave = &plugin.controls[2];
        assert_eq!(wave.choices, vec!["Sine".to_string(), "Square".to_string()]);
        assert!(parse_plugin("(osc 440 1)").is_err());
    }

    #[test]
    fn runs_generate_plugin_with_controls() {
        let plugin = parse_plugin(TONE_PLUGIN).unwrap();
        let result = run_plugin(
            &plugin,
            &[("freq".to_string(), 441.0), ("dur".to_string(), 0.1)],
            None,
            None,
            44_100,
        )
        .unwrap();
        match result {
            NyquistResult::Sound(s) => {
                assert_eq!(s.frames(), 4410);
                assert!(s.peak() > 0.99);
            }
            other => panic!("expected sound, got {other:?}"),
        }
        // Out-of-range control values are clamped to the declared max.
        let result = run_plugin(&plugin, &[("dur".to_string(), 999.0)], None, None, 8_000).unwrap();
        match result {
            NyquistResult::Sound(s) => assert_eq!(s.frames(), 80_000),
            other => panic!("expected sound, got {other:?}"),
        }
    }

    #[test]
    fn runs_process_plugin_on_track() {
        let plugin = parse_plugin(AMPLIFY_PLUGIN).unwrap();
        assert_eq!(plugin.plugin_type, PluginType::Process);
        let input = Sound::mono(vec![0.25, -0.25, 0.1], 44_100);
        let result = run_plugin(&plugin, &[], Some(input), None, 44_100).unwrap();
        match result {
            NyquistResult::Sound(s) => {
                // +6 dB ~= x1.995
                assert!((s.channels[0][0] - 0.4988).abs() < 0.001);
                assert!((s.channels[0][1] + 0.4988).abs() < 0.001);
            }
            other => panic!("expected sound, got {other:?}"),
        }
    }

    #[test]
    fn analyze_plugin_returns_text() {
        let plugin = parse_plugin(
            ";nyquist plug-in\n;type analyze\n;name \"Peak\"\n\
             (format nil \"frames=~a rate=~a\" (snd-length *track*) *sound-srate*)\n",
        )
        .unwrap();
        let input = Sound::mono(vec![0.0; 100], 48_000);
        let result = run_plugin(&plugin, &[], Some(input), None, 48_000).unwrap();
        match result {
            NyquistResult::Text(text) => assert_eq!(text, "frames=100 rate=48000"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn errors_are_reported_not_panics() {
        assert!(Interpreter::new(44_100).eval_str("(nosuchfn 1)").is_err());
        assert!(Interpreter::new(44_100).eval_str("(+ 1").is_err());
        assert!(Interpreter::new(44_100).eval_str("undefined-var").is_err());
        assert!(Interpreter::new(44_100)
            .eval_str("(progn (defun f (x) (f x)) (f 1))")
            .is_err());
    }
}
