//! Score a text file like the agent does (local debugging of false blocks).
//! `cargo run -p blockit-detect --example score -- FILE [--lines]`
//! Prints scores and decisions only, never the text.
use blockit_detect::blur::{BlurList, decide};
use blockit_detect::text::TermList;
use blockit_detect::Strictness;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("FILE");
    let lines = args.next().as_deref() == Some("--lines");
    let text = std::fs::read_to_string(path).expect("read");
    let (terms, blur) = (TermList::builtin(), BlurList::builtin());
    let show = |label: &str, t: &str| {
        let s = terms.score(t);
        println!(
            "{label}: tokens {} hits {} occurrences {} blurred {} explicit {:.1} suggestive {:.1} negative {:.1} -> {:?}",
            s.tokens,
            s.hits,
            s.occurrences,
            blur.count(t),
            s.explicit,
            s.suggestive,
            s.negative,
            decide(&terms, &blur, t, Strictness::Standard)
        );
    };
    show("whole", &text);
    if lines {
        for (i, l) in text.lines().enumerate() {
            if terms.score(l).hits > 0 {
                show(&format!("line {}", i + 1), l);
            }
        }
    }
}
