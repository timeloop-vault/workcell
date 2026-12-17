//! Workcell binary. Skeleton only: it will host the control plane.

/// Returns the startup banner.
fn banner() -> String {
    format!(
        "{} {}\nThis is a skeleton: no functionality yet.",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    )
}

fn main() {
    println!("{}", banner());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_names_the_crate_and_says_skeleton() {
        let text = banner();
        assert!(text.starts_with("workcell "));
        assert!(text.contains("skeleton"));
    }
}
