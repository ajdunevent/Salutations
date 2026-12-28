//! Search operators: `from:`, `to:`, `subject:`, `is:`, `has:attachment`,
//! `before:`, and `after:`, around plain search text.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Unread,
    Read,
    Starred,
    Replied,
    Forwarded,
}

impl State {
    pub const ALL: [State; 5] = [State::Unread, State::Read, State::Starred, State::Replied, State::Forwarded];

    pub fn key(self) -> &'static str {
        match self {
            State::Unread => "unread",
            State::Read => "read",
            State::Starred => "starred",
            State::Replied => "replied",
            State::Forwarded => "forwarded",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            State::Unread => "Unread",
            State::Read => "Read",
            State::Starred => "Starred",
            State::Replied => "Replied",
            State::Forwarded => "Forwarded",
        }
    }

    fn expression(self) -> &'static str {
        match self {
            State::Unread => "(not (system-flag \"seen\"))",
            State::Read => "(system-flag \"seen\")",
            State::Starred => "(system-flag \"flagged\")",
            State::Replied => "(system-flag \"answered\")",
            State::Forwarded => "(user-flag \"$Forwarded\")",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    From(String),
    To(String),
    Subject(String),
    Is(State),
    HasAttachment,
    /// A date as YYYY-MM-DD: sent before that day starts.
    Before(String),
    /// Sent on that day or later.
    After(String),
}

/// The operators the menu and suggestions offer, as typed.
pub const OPERATORS: [&str; 6] = ["from:", "to:", "subject:", "has:attachment", "before:", "after:"];

impl Term {
    /// Parses one complete operator word, such as `from:priya`.
    pub fn parse(word: &str) -> Option<Term> {
        let (key, value) = word.split_once(':')?;
        let value = unquote(value);
        let key = key.to_ascii_lowercase();
        if value.is_empty() {
            return None;
        }
        Some(match key.as_str() {
            "from" => Term::From(value),
            "to" => Term::To(value),
            "subject" => Term::Subject(value),
            "is" => Term::Is(*State::ALL.iter().find(|s| s.key().eq_ignore_ascii_case(&value))?),
            "has" if value.eq_ignore_ascii_case("attachment") || value.eq_ignore_ascii_case("attachments") => Term::HasAttachment,
            "before" => Term::Before(date(&value)?),
            "after" => Term::After(date(&value)?),
            _ => return None,
        })
    }

    /// The term as typed, quoted when needed.
    pub fn text(&self) -> String {
        let q = |k: &str, v: &str| if v.contains(char::is_whitespace) { format!("{k}:\"{v}\"") } else { format!("{k}:{v}") };
        match self {
            Term::From(v) => q("from", v),
            Term::To(v) => q("to", v),
            Term::Subject(v) => q("subject", v),
            Term::Is(s) => format!("is:{}", s.key()),
            Term::HasAttachment => "has:attachment".to_string(),
            Term::Before(d) => format!("before:{d}"),
            Term::After(d) => format!("after:{d}"),
        }
    }

    /// The pill's text.
    pub fn label(&self) -> String {
        match self {
            Term::From(v) => format!("From: {v}"),
            Term::To(v) => format!("To: {v}"),
            Term::Subject(v) => format!("Subject: {v}"),
            Term::Is(s) => s.label().to_string(),
            Term::HasAttachment => "Has attachment".to_string(),
            Term::Before(d) => format!("Before {}", shown_date(d)),
            Term::After(d) => format!("After {}", shown_date(d)),
        }
    }

    fn expression(&self) -> String {
        let day = |d: &str| {
            let mut parts = d.split('-').filter_map(|p| p.parse::<i32>().ok());
            let (y, m, dd) = (parts.next()?, parts.next()?, parts.next()?);
            glib::DateTime::new(&glib::TimeZone::local(), y, m, dd, 0, 0, 0.0).ok().map(|t| t.to_unix())
        };
        match self {
            Term::From(v) => format!("(header-contains \"from\" \"{}\")", escape(v)),
            Term::To(v) => format!("(or (header-contains \"to\" \"{0}\") (header-contains \"cc\" \"{0}\"))", escape(v)),
            Term::Subject(v) => format!("(header-contains \"subject\" \"{}\")", escape(v)),
            Term::Is(s) => s.expression().to_string(),
            Term::HasAttachment => "(system-flag \"attachments\")".to_string(),
            Term::Before(d) => day(d).map(|t| format!("(< (get-sent-date) {t})")).unwrap_or_default(),
            Term::After(d) => day(d).map(|t| format!("(>= (get-sent-date) {t})")).unwrap_or_default(),
        }
    }
}

fn shown_date(d: &str) -> String {
    let mut p = d.split('-').filter_map(|p| p.parse::<i32>().ok());
    let (Some(y), Some(m), Some(dd)) = (p.next(), p.next(), p.next()) else { return d.to_string() };
    glib::DateTime::new(&glib::TimeZone::local(), y, m, dd, 12, 0, 0.0)
        .map(|t| crate::dates::format(t.to_unix(), "yMMMd"))
        .unwrap_or_else(|_| d.to_string())
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v).trim().to_string()
}

/// YYYY-MM-DD, with slashes or dots accepted, as a valid date.
fn date(v: &str) -> Option<String> {
    let parts: Vec<i32> = v.split(['-', '/', '.']).map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [y, m, d] = parts[..] else { return None };
    glib::DateTime::new(&glib::TimeZone::utc(), y, m, d, 0, 0, 0.0).ok()?;
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

fn escape(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Splits on whitespace outside quotes.
pub fn words(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in query.chars() {
        if c == '"' {
            quoted = !quoted;
            cur.push(c);
        } else if c.is_whitespace() && !quoted {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub terms: Vec<Term>,
    /// The words that are not operators, matched in the sender,
    /// recipients, subject, or body.
    pub text: String,
}

impl Query {
    pub fn parse(query: &str) -> Query {
        let mut q = Query::default();
        let mut text = Vec::new();
        for w in words(query) {
            match Term::parse(&w) {
                Some(t) => q.terms.push(t),
                None => text.push(w),
            }
        }
        q.text = text.join(" ");
        q
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.text.is_empty()
    }

    fn with(&self, text: Option<String>) -> String {
        let mut all: Vec<String> = self.terms.iter().map(Term::expression).filter(|e| !e.is_empty()).collect();
        all.extend(text);
        match all.len() {
            0 => "(match-all #t)".to_string(),
            1 => format!("(match-all {})", all[0]),
            _ => format!("(match-all (and {}))", all.join(" ")),
        }
    }

    /// The search of the summary: the text in From, To, Cc, or Subject.
    pub fn summary_expression(&self) -> String {
        let text = (!self.text.is_empty()).then(|| {
            let q = escape(&self.text);
            let any: Vec<String> = ["from", "to", "cc", "subject"].iter().map(|h| format!("(header-contains \"{h}\" \"{q}\")")).collect();
            format!("(or {})", any.join(" "))
        });
        self.with(text)
    }

    /// The search of bodies, which IMAPX sends to the server; None without
    /// text, since the summary search has every match then.
    pub fn body_expression(&self) -> Option<String> {
        (!self.text.is_empty()).then(|| self.with(Some(format!("(body-contains \"{}\")", escape(&self.text)))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_terms_and_text() {
        let q = Query::parse("cabin from:\"Priya N\" has:attachment is:UNREAD weekend");
        assert_eq!(q.text, "cabin weekend");
        assert_eq!(q.terms, vec![Term::From("Priya N".into()), Term::HasAttachment, Term::Is(State::Unread)]);
    }

    #[test]
    fn unknown_or_incomplete_operators_are_text() {
        let q = Query::parse("is:urgent from: note:x before:2026-13-01");
        assert!(q.terms.is_empty());
        assert_eq!(q.text, "is:urgent from: note:x before:2026-13-01");
    }

    #[test]
    fn dates() {
        assert_eq!(Term::parse("after:2026/1/5"), Some(Term::After("2026-01-05".into())));
        assert_eq!(Term::parse("before:2026-02-30"), None);
    }

    #[test]
    fn expressions() {
        let q = Query::parse("is:starred");
        assert_eq!(q.summary_expression(), "(match-all (system-flag \"flagged\"))");
        assert_eq!(q.body_expression(), None);
        let q = Query::parse("from:priya cab\"in");
        assert_eq!(
            q.body_expression().as_deref(),
            Some("(match-all (and (header-contains \"from\" \"priya\") (body-contains \"cab\\\"in\")))")
        );
    }

    #[test]
    fn round_trip() {
        for w in ["from:\"Priya N\"", "is:forwarded", "has:attachment", "before:2026-12-01"] {
            assert_eq!(Term::parse(w).unwrap().text(), w);
        }
    }
}
