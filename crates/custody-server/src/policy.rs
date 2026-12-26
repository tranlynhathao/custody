//! Who may do what. Every handler asks [`allows`]; no other code compares roles.

use serde::{Deserialize, Serialize};

/// Roles that come with the sign-in token and are not tied to a case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Global {
    /// Opens cases and leads the ones they open.
    Supervisor,
    /// Records office: holds, retention and deletion.
    Records,
    /// Reads histories and the whole log, never file content.
    Auditor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaseRole {
    Lead,
    Contributor,
    Viewer,
}

impl CaseRole {
    pub fn as_str(self) -> &'static str {
        match self {
            CaseRole::Lead => "lead",
            CaseRole::Contributor => "contributor",
            CaseRole::Viewer => "viewer",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [CaseRole::Lead, CaseRole::Contributor, CaseRole::Viewer]
            .into_iter()
            .find(|r| r.as_str() == s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    OpenCase,
    ManageMembers,
    ViewCase,
    ViewContent,
    ViewHistory,
    Upload,
    Redact,
    Export,
    SetHold,
    SetRetention,
    Delete,
    ReadLog,
    EnrolCamera,
}

pub fn allows(global: &[Global], case: Option<CaseRole>, action: Action) -> bool {
    use Action::*;
    let has = |g| global.contains(&g);
    let lead = case == Some(CaseRole::Lead);
    let writer = lead || case == Some(CaseRole::Contributor);
    let member = case.is_some();
    match action {
        OpenCase | EnrolCamera => has(Global::Supervisor),
        ManageMembers | Export => lead,
        Upload | Redact => writer,
        ViewContent => member,
        ViewCase | ViewHistory => member || has(Global::Auditor) || has(Global::Records),
        SetHold => lead || has(Global::Records),
        SetRetention | Delete => has(Global::Records),
        ReadLog => has(Global::Auditor),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    const ALL: [Action; 13] = [
        OpenCase,
        ManageMembers,
        ViewCase,
        ViewContent,
        ViewHistory,
        Upload,
        Redact,
        Export,
        SetHold,
        SetRetention,
        Delete,
        ReadLog,
        EnrolCamera,
    ];

    fn granted(global: &[Global], case: Option<CaseRole>) -> Vec<Action> {
        ALL.into_iter()
            .filter(|a| allows(global, case, *a))
            .collect()
    }

    #[test]
    fn each_role_gets_exactly_this() {
        assert_eq!(granted(&[], None), []);
        assert_eq!(
            granted(&[], Some(CaseRole::Viewer)),
            [ViewCase, ViewContent, ViewHistory]
        );
        assert_eq!(
            granted(&[], Some(CaseRole::Contributor)),
            [ViewCase, ViewContent, ViewHistory, Upload, Redact]
        );
        assert_eq!(
            granted(&[], Some(CaseRole::Lead)),
            [
                ManageMembers,
                ViewCase,
                ViewContent,
                ViewHistory,
                Upload,
                Redact,
                Export,
                SetHold
            ]
        );
        assert_eq!(
            granted(&[Global::Supervisor], None),
            [OpenCase, EnrolCamera]
        );
        assert_eq!(
            granted(&[Global::Records], None),
            [ViewCase, ViewHistory, SetHold, SetRetention, Delete]
        );
        assert_eq!(
            granted(&[Global::Auditor], None),
            [ViewCase, ViewHistory, ReadLog]
        );
    }
}
