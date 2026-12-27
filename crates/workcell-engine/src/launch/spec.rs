//! How to start a child process, and the files its session home needs.

use std::collections::BTreeMap;

/// A file a harness needs in its session home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFile {
    /// Path relative to the session home, with forward slashes.
    pub path: String,
    /// The content to write.
    pub contents: String,
}

/// How to start a harness as a child process speaking ACP on stdio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    /// The command to run.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Names of variables copied from the engine's own environment. Only names are ever logged.
    pub env_passthrough: Vec<String>,
    /// Fixed environment pairs. The values must not be secret.
    pub env_fixed: BTreeMap<String, String>,
}

impl LaunchSpec {
    /// A spec that runs `command` with no arguments and no environment.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            env_passthrough: Vec::new(),
            env_fixed: BTreeMap::new(),
        }
    }

    /// Set the arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Pass the named variable through from the engine's environment.
    #[must_use]
    pub fn pass_through(mut self, name: impl Into<String>) -> Self {
        self.env_passthrough.push(name.into());
        self
    }

    /// Set a fixed, non-secret variable.
    #[must_use]
    pub fn fixed(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_fixed.insert(name.into(), value.into());
        self
    }

    /// The environment the child gets: each passed-through variable that `lookup` finds, then
    /// the fixed pairs, which win on a clash.
    pub fn resolve_env(&self, lookup: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = self
            .env_passthrough
            .iter()
            .filter_map(|name| lookup(name).map(|value| (name.clone(), value)))
            .collect();
        env.extend(self.env_fixed.clone());
        env
    }

    /// Every variable name this spec sets or passes, sorted. Never values.
    #[must_use]
    pub fn env_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .env_passthrough
            .iter()
            .chain(self.env_fixed.keys())
            .cloned()
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_env_copies_only_found_variables_and_fixed_wins() {
        let spec = LaunchSpec::new("x")
            .pass_through("FOUND")
            .pass_through("MISSING")
            .pass_through("CLASH")
            .fixed("CLASH", "fixed")
            .fixed("LITERAL", "lit");
        let env = spec.resolve_env(|name| match name {
            "FOUND" => Some("one".to_owned()),
            "CLASH" => Some("passed".to_owned()),
            _ => None,
        });
        let expected: BTreeMap<String, String> =
            [("FOUND", "one"), ("CLASH", "fixed"), ("LITERAL", "lit")]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
        assert_eq!(env, expected);
    }

    #[test]
    fn env_names_are_sorted_and_have_no_values() {
        let spec = LaunchSpec::new("x")
            .pass_through("B")
            .fixed("A", "secret-looking-value")
            .fixed("B", "other");
        assert_eq!(spec.env_names(), ["A", "B"]);
    }
}
