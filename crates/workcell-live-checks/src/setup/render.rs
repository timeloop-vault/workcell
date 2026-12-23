//! `render-config`: the opencode config, with the upstream URL and the model id written into the
//! template. stdin is the secrets, a line `---`, then the template.

use crate::secrets::{Secrets, SecretsError};

const SEPARATOR: &str = "---";
const MARKERS: [&str; 2] = ["@UPSTREAM@", "@MODEL@"];

/// No variant carries any of the input.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RenderError {
    #[error("stdin holds no line --- between the secrets and the template")]
    NoSeparator,
    #[error(transparent)]
    Secrets(#[from] SecretsError),
    #[error(
        "the model id must be of letters, digits and . _ : / % + ~ - only (no @, white space, \
         quotes or control characters)"
    )]
    BadModel,
    #[error("the template does not hold {0} exactly once")]
    Marker(&'static str),
}

/// Whether a model id is not empty and holds only the characters allowed in one. `@` is not
/// among them: it marks the places in the template.
#[must_use]
pub fn plain_model(model: &str) -> bool {
    !model.is_empty()
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/%+~-".contains(c))
}

/// The config, from all of stdin.
///
/// # Errors
///
/// When the input, the upstream, the model or the template is not as it must be.
pub fn render(input: &str, model: &str) -> Result<String, RenderError> {
    let input = input.replace('\r', "");
    let mut secrets = String::new();
    let mut rest = input.as_str();
    loop {
        if rest.is_empty() {
            return Err(RenderError::NoSeparator);
        }
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        rest = after;
        if line == SEPARATOR {
            break;
        }
        secrets = secrets + line + "\n";
    }
    let secrets = Secrets::from_caller(&secrets)?;
    let upstream = secrets.upstream.ok_or(SecretsError::MissingUpstream)?;
    if !plain_model(model) {
        return Err(RenderError::BadModel);
    }
    for marker in MARKERS {
        if rest.matches(marker).count() != 1 {
            return Err(RenderError::Marker(marker));
        }
    }
    let text = rest
        .replace(MARKERS[0], &upstream)
        .replace(MARKERS[1], model);
    Ok(format!("{}\n", text.trim_end_matches('\n')))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "upstream=http://models.example.com:8000/v1\n";
    const TEMPLATE: &str = "a: \"@UPSTREAM@\"\nb: \"@MODEL@\"\n";

    fn input(secrets: &str, template: &str) -> String {
        format!("{secrets}---\n{template}")
    }

    #[test]
    fn both_markers_are_replaced() {
        let out = render(&input(URL, TEMPLATE), "m/x:1").unwrap();
        assert_eq!(
            out,
            "a: \"http://models.example.com:8000/v1\"\nb: \"m/x:1\"\n"
        );
        // A later --- is the template's, and CR is dropped.
        let template = format!("---\r\n{}\r\n\r\n", TEMPLATE.replace('\n', "\r\n"));
        let out = render(&input(URL, &template), "m").unwrap();
        assert!(out.starts_with("---\na: ") && out.ends_with("\"m\"\n"));
        // The key may come along; it is in no config.
        let with_key = format!("{URL}key=sk-test-not-a-real-key\n");
        assert!(
            !render(&input(&with_key, TEMPLATE), "m")
                .unwrap()
                .contains("sk-test")
        );
    }

    #[test]
    fn every_refusal() {
        let refused = |text: &str, model: &str| render(text, model).unwrap_err();
        assert_eq!(refused(URL, "m"), RenderError::NoSeparator);
        assert_eq!(refused("", "m"), RenderError::NoSeparator);
        assert_eq!(
            refused(&input("", TEMPLATE), "m"),
            SecretsError::MissingUpstream.into()
        );
        for url in [
            "",
            "models.example.com/v1",
            "http://models.example.com/v2",
            "http://u@models.example.com/v1",
            "http://models.example.com:x/v1",
            "http://a b/v1",
        ] {
            let text = input(&format!("upstream={url}\n"), TEMPLATE);
            assert_eq!(refused(&text, "m"), SecretsError::BadUpstream.into());
        }
        assert_eq!(
            refused(&input("token=x\n", TEMPLATE), "m"),
            SecretsError::UnknownLine.into()
        );
        for model in ["", "a b", "a@b", "a\"b", "a\nb", "$x", "a#b"] {
            assert_eq!(
                refused(&input(URL, TEMPLATE), model),
                RenderError::BadModel,
                "{model:?}"
            );
        }
        for marker in MARKERS {
            for template in [
                TEMPLATE.replace(marker, "x"),
                format!("{TEMPLATE}{marker}\n"),
                TEMPLATE.replace(marker, &format!("{marker}{marker}")),
            ] {
                assert_eq!(
                    refused(&input(URL, &template), "m"),
                    RenderError::Marker(marker)
                );
            }
        }
    }
}
