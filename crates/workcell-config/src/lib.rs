//! The generic config model and the generator. See docs/adr/0004-generic-config-and-generator.md.
//!
//! This crate is a placeholder and holds no logic yet.

/// Name of this crate, from Cargo metadata.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_set() {
        assert_eq!(CRATE_NAME, "workcell-config");
    }
}
