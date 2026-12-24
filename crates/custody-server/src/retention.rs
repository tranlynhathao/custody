//! How long each kind of case keeps its files.

use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct Retention(BTreeMap<String, Option<u32>>);

impl Default for Retention {
    /// Example values; an agency sets its own from its records schedule.
    fn default() -> Self {
        Self::parse("traffic=90,incident=365,felony=2555,homicide=keep").expect("a fixed schedule")
    }
}

impl Retention {
    /// `kind=days,kind=keep`
    pub fn parse(text: &str) -> Option<Self> {
        text.split(',')
            .map(|pair| {
                let (kind, days) = pair.trim().split_once('=')?;
                let days = match days {
                    "keep" => None,
                    n => Some(n.parse().ok()?),
                };
                Some((kind.to_string(), days))
            })
            .collect::<Option<BTreeMap<_, _>>>()
            .map(Self)
    }

    /// `None` for an unknown kind, `Some(None)` for a kind that is never deleted by age.
    pub fn days(&self, kind: &str) -> Option<Option<u32>> {
        self.0.get(kind).copied()
    }
}
