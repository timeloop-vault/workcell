//! Candidate 1b: what `serde-saphyr` offers beyond plain `Value`: `Commented<T>` and
//! `Spanned<T>`. Prints what they capture.

use serde::{Deserialize, Serialize};
use serde_saphyr::{Commented, Spanned};

#[derive(Debug, Deserialize, Serialize)]
struct Typed {
    name: Commented<String>,
    count: Commented<i64>,
    label: Commented<String>,
}

#[derive(Debug, Deserialize)]
struct Located {
    name: Spanned<String>,
    label: Spanned<String>,
}

const SRC: &str =
    "# lead comment\nname: foo # trailing on name\ncount: 2\n# above label\nlabel: 'it'\n";

pub fn run() {
    println!("--- serde-saphyr Commented<T> / Spanned<T> probe ---");
    println!("input:\n{SRC}");
    match serde_saphyr::from_str::<Typed>(SRC) {
        Ok(t) => {
            println!(
                "Commented captured: name={:?} count={:?} label={:?}",
                t.name.1, t.count.1, t.label.1
            );
            match serde_saphyr::to_string(&t) {
                Ok(out) => println!("re-serialized:\n{out}"),
                Err(e) => println!("serialize error: {e}"),
            }
        }
        Err(e) => println!("Commented parse error: {e}"),
    }
    match serde_saphyr::from_str::<Located>(SRC) {
        Ok(l) => {
            for (n, s) in [("name", &l.name), ("label", &l.label)] {
                let sp = s.referenced.span();
                println!(
                    "Spanned {n}: value={:?} line={} column={} char offset={} char len={} byte offset={:?} byte len={:?}",
                    s.value,
                    s.referenced.line(),
                    s.referenced.column(),
                    sp.offset(),
                    sp.len(),
                    sp.byte_offset(),
                    sp.byte_len()
                );
            }
        }
        Err(e) => println!("Spanned parse error: {e}"),
    }
    println!();
}
