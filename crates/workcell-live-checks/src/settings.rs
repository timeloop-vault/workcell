//! The non-secret settings of a run.

/// Where the unit runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bed {
    /// A plain Docker container (`container.sh`).
    Container,
    /// A colima/k3s pod (`run.sh`).
    Pod,
}

impl Bed {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "container" => Some(Self::Container),
            "pod" => Some(Self::Pod),
            _ => None,
        }
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Pod => "pod",
        }
    }

    /// The name the bed's script gives its unit.
    #[must_use]
    pub fn unit_name(self) -> &'static str {
        match self {
            Self::Container => "wce2e-container",
            Self::Pod => "wce2e",
        }
    }
}

/// Which harness and model provider the checks run against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Claude,
    Opencode,
}

impl Mode {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "claude" => Some(Self::Claude),
            "opencode" => Some(Self::Opencode),
            _ => None,
        }
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Opencode => "opencode",
        }
    }
}

/// What one check is told. Secrets are not here: see [`crate::secrets::Secrets`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckSettings {
    pub bed: Bed,
    pub mode: Mode,
    /// The model id of the server; set in opencode mode.
    pub model: Option<String>,
    /// The run id check 4 reported, for checks 2, 3 and 5.
    pub run_id: Option<String>,
    /// The workflow check 7 stops serve in the middle of.
    pub c7_g_workflow: String,
}
