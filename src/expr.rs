//! Tiny arithmetic expressions over named variables, used by `reshape` to pick and move vertices by rule.
//! Grammar: or > and > not > comparison > + - > * / % > unary - > ^ > atom (number, variable, call, parentheses).

#[derive(Debug, Clone)]
pub enum Node {
    Num(f64),
    Var(usize),
    Neg(Box<Node>),
    Not(Box<Node>),
    Bin(u8, Box<Node>, Box<Node>),
    Call(&'static str, Vec<Node>),
}

pub const FUNCS: &[(&str, usize)] = &[
    ("sin", 1), ("cos", 1), ("tan", 1), ("abs", 1), ("sqrt", 1), ("floor", 1), ("ceil", 1), ("sign", 1), ("exp", 1), ("log", 1),
    ("min", 2), ("max", 2), ("pow", 2), ("atan2", 2), ("mod", 2), ("step", 2),
    ("clamp", 3), ("mix", 3), ("smoothstep", 3), ("noise", 3), ("length", 3), ("if", 3),
];

struct P<'a> {
    s: &'a [u8],
    i: usize,
    vars: &'a [&'a str],
}

impl<'a> P<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(t.as_bytes()) {
            // A word operator must not be the start of a longer name.
            if t.as_bytes()[0].is_ascii_alphabetic() {
                if let Some(c) = self.s.get(self.i + t.len()) {
                    if c.is_ascii_alphanumeric() || *c == b'_' {
                        return false;
                    }
                }
            }
            self.i += t.len();
            return true;
        }
        false
    }
    fn or(&mut self) -> Result<Node, String> {
        let mut l = self.and()?;
        while self.eat("or") || self.eat("||") {
            l = Node::Bin(b'|', Box::new(l), Box::new(self.and()?));
        }
        Ok(l)
    }
    fn and(&mut self) -> Result<Node, String> {
        let mut l = self.not()?;
        while self.eat("and") || self.eat("&&") {
            l = Node::Bin(b'&', Box::new(l), Box::new(self.not()?));
        }
        Ok(l)
    }
    fn not(&mut self) -> Result<Node, String> {
        if self.eat("not") {
            return Ok(Node::Not(Box::new(self.not()?)));
        }
        self.cmp()
    }
    fn cmp(&mut self) -> Result<Node, String> {
        let l = self.sum()?;
        for (t, c) in [("<=", b'l'), (">=", b'g'), ("==", b'='), ("!=", b'!'), ("<", b'<'), (">", b'>')] {
            if self.eat(t) {
                return Ok(Node::Bin(c, Box::new(l), Box::new(self.sum()?)));
            }
        }
        Ok(l)
    }
    fn sum(&mut self) -> Result<Node, String> {
        let mut l = self.prod()?;
        loop {
            if self.eat("+") {
                l = Node::Bin(b'+', Box::new(l), Box::new(self.prod()?));
            } else if self.eat("-") {
                l = Node::Bin(b'-', Box::new(l), Box::new(self.prod()?));
            } else {
                return Ok(l);
            }
        }
    }
    fn prod(&mut self) -> Result<Node, String> {
        let mut l = self.unary()?;
        loop {
            if self.eat("*") {
                l = Node::Bin(b'*', Box::new(l), Box::new(self.unary()?));
            } else if self.eat("/") {
                l = Node::Bin(b'/', Box::new(l), Box::new(self.unary()?));
            } else if self.eat("%") {
                l = Node::Bin(b'%', Box::new(l), Box::new(self.unary()?));
            } else {
                return Ok(l);
            }
        }
    }
    fn unary(&mut self) -> Result<Node, String> {
        if self.eat("-") {
            return Ok(Node::Neg(Box::new(self.unary()?)));
        }
        if self.eat("+") {
            return self.unary();
        }
        let b = self.atom()?;
        if self.eat("^") || self.eat("**") {
            return Ok(Node::Bin(b'^', Box::new(b), Box::new(self.unary()?)));
        }
        Ok(b)
    }
    fn atom(&mut self) -> Result<Node, String> {
        self.ws();
        if self.eat("(") {
            let n = self.or()?;
            if !self.eat(")") {
                return Err(format!("missing ')' at position {}", self.i));
            }
            return Ok(n);
        }
        let start = self.i;
        if self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
                self.i += 1;
            }
            if self.i < self.s.len() && (self.s[self.i] == b'e' || self.s[self.i] == b'E') {
                let save = self.i;
                self.i += 1;
                if self.i < self.s.len() && (self.s[self.i] == b'-' || self.s[self.i] == b'+') {
                    self.i += 1;
                }
                if self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                        self.i += 1;
                    }
                } else {
                    self.i = save;
                }
            }
            let t = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
            return t.parse().map(Node::Num).map_err(|_| format!("bad number '{t}'"));
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_') {
            self.i += 1;
        }
        let word = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
        if word.is_empty() {
            let rest = std::str::from_utf8(&self.s[start..]).unwrap_or("");
            return Err(if rest.is_empty() { "the expression ends too early".into() } else { format!("unexpected '{}' at position {start}", rest.chars().next().unwrap()) });
        }
        if word == "pi" {
            return Ok(Node::Num(std::f64::consts::PI));
        }
        if self.eat("(") {
            let (name, arity) = FUNCS.iter().find(|f| f.0 == word).copied().ok_or_else(|| format!("unknown function '{word}'. Functions: {}", FUNCS.iter().map(|f| f.0).collect::<Vec<_>>().join(", ")))?;
            let mut args = vec![];
            if !self.eat(")") {
                loop {
                    args.push(self.or()?);
                    if self.eat(")") {
                        break;
                    }
                    if !self.eat(",") {
                        return Err(format!("expected ',' or ')' in {name}(...)"));
                    }
                }
            }
            if args.len() != arity {
                return Err(format!("{name} takes {arity} argument(s), got {}", args.len()));
            }
            return Ok(Node::Call(name, args));
        }
        match self.vars.iter().position(|v| *v == word) {
            Some(i) => Ok(Node::Var(i)),
            None => Err(format!("unknown name '{word}'. Variables: {}", self.vars.join(", "))),
        }
    }
}

pub fn parse(src: &str, vars: &[&str]) -> Result<Node, String> {
    let mut p = P { s: src.as_bytes(), i: 0, vars };
    let n = p.or()?;
    p.ws();
    if p.i < p.s.len() {
        return Err(format!("unexpected '{}' at position {}", &src[p.i..].chars().next().unwrap(), p.i));
    }
    Ok(n)
}

fn b(v: bool) -> f64 {
    if v { 1.0 } else { 0.0 }
}

pub fn eval(n: &Node, v: &[f64]) -> f64 {
    match n {
        Node::Num(x) => *x,
        Node::Var(i) => v[*i],
        Node::Neg(a) => -eval(a, v),
        Node::Not(a) => b(eval(a, v) == 0.0),
        Node::Bin(op, l, r) => {
            let (x, y) = (eval(l, v), eval(r, v));
            match op {
                b'+' => x + y,
                b'-' => x - y,
                b'*' => x * y,
                b'/' => x / y,
                b'%' => x.rem_euclid(y),
                b'^' => x.powf(y),
                b'<' => b(x < y),
                b'>' => b(x > y),
                b'l' => b(x <= y),
                b'g' => b(x >= y),
                b'=' => b((x - y).abs() < 1e-9),
                b'!' => b((x - y).abs() >= 1e-9),
                b'&' => b(x != 0.0 && y != 0.0),
                _ => b(x != 0.0 || y != 0.0),
            }
        }
        Node::Call(name, a) => {
            let g = |i: usize| eval(&a[i], v);
            match *name {
                "sin" => g(0).sin(),
                "cos" => g(0).cos(),
                "tan" => g(0).tan(),
                "abs" => g(0).abs(),
                "sqrt" => g(0).max(0.0).sqrt(),
                "floor" => g(0).floor(),
                "ceil" => g(0).ceil(),
                "sign" => g(0).signum(),
                "exp" => g(0).exp(),
                "log" => g(0).max(1e-300).ln(),
                "min" => g(0).min(g(1)),
                "max" => g(0).max(g(1)),
                "pow" => g(0).powf(g(1)),
                "atan2" => g(0).atan2(g(1)),
                "mod" => g(0).rem_euclid(g(1)),
                "step" => b(g(1) >= g(0)),
                "clamp" => g(0).clamp(g(1).min(g(2)), g(2).max(g(1))),
                "mix" => g(0) + (g(1) - g(0)) * g(2),
                "smoothstep" => {
                    let t = ((g(2) - g(0)) / (g(1) - g(0))).clamp(0.0, 1.0);
                    t * t * (3.0 - 2.0 * t)
                }
                "noise" => crate::ops::noise3(crate::mesh::V3::new(g(0), g(1), g(2)), 0),
                "length" => (g(0) * g(0) + g(1) * g(1) + g(2) * g(2)).sqrt(),
                _ => {
                    if g(0) != 0.0 { g(1) } else { g(2) }
                }
            }
        }
    }
}
