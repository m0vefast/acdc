//! A text cut where one file ends and the next starts is drawn as the same words written in one
//! file are.

use std::collections::HashMap;

use acdc_converters_core::Options;
use acdc_converters_html::{Converter, HtmlVariant, RenderOptions};
use acdc_parser::{
    IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind, IncludeSourceTarget,
    Options as ParserOptions, SafeMode, parse,
};

type Error = Box<dyn std::error::Error>;

/// `$` where the lines of the include go.
const STRUCTURES: &[&str] = &[
    "$",
    "it's -- a \"quote\"...\n$\n-- it's \"a...",
    "[%hardbreaks]\nabove\n$\nbelow",
    "above +\n$\nbelow",
    "== Title\n\n$",
    "----\n$\n----",
    "----\nabove\n\n$\n\nbelow\n----",
    "[source,rust]\n----\nfn above() {} // <1>\n$\nfn below() {} // <2>\n----\n<1> one\n<2> two",
    "[source,xml]\n----\n<a/><!--1-->\n$\n<b/><!--2-->\n----\n<1> one\n<2> two",
    "[source,ruby,linenums]\n----\n$\n----",
    "[source,indent=2]\n----\n    above\n$\n    below\n----",
    "[listing,subs=\"+quotes,+macros\"]\n----\n*above*\n$\nhttps://x.org[below]\n----",
    "....\n$\n....",
    "[literal]\n$",
    "[verse]\n____\nabove\n$\n____",
    "____\n$\n____",
    "* above\n$\n* below",
    "term:: above\n$",
    "say **above\n$\nbelow** now",
    "say https://x.org[above\n$\nbelow] now",
    "say footnote:[above\n$\nbelow] now",
    "say ((above\n$\nbelow)) and (((above\n$\nbelow))) now",
    ":experimental:\n\nsay btn:[above\n$\nbelow] now",
    "|===\n|above\n$\n|below\n|===",
    "|===\na|above\n$\nl|above\n$\nm|above\n$\n|===",
    "++++\n<b>\n$\n</b>\n++++",
    "say +++<b>\n$\n</b>+++ and pass:q[*above*\n$\n] now",
    "[stem]\n++++\na\n$\nb\n++++",
];

const DIRECTIVES: &[&str] = &[
    "held.py[]",
    "held.py[lines=1;3;5]",
    "held.py[tag=t]",
    "held.py[indent=0]",
    "held.py[indent=3]",
    "held.py[leveloffset=+1]",
    "outer.adoc[]",
    "gone.adoc[]",
];

const HELD: &[&str] = &[
    "it's -- one\n\"two\" three...\nx <1> => y\n# tag::t[]\n*bold* text +\nlast -- it's\n# end::t[]\n",
    "  let a = 1;\n\n    // 第二 😀\n# tag::t[]\n   \n  let b = '2';\n# end::t[]\n  }",
    "one\n",
];

fn options(files: HashMap<&'static str, String>) -> Result<ParserOptions<'static>, Error> {
    let load = move |target: &IncludeSourceTarget| {
        let name = match target {
            IncludeSourceTarget::File(path) => path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
            _ => "",
        };
        files
            .get(name)
            .map(|text| IncludeSource::from_string(text.clone()))
            .ok_or_else(|| IncludeSourceError::new(IncludeSourceErrorKind::NotFound, name.to_owned()))
    };
    Ok(ParserOptions::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .with_base_dir(std::env::temp_dir())
        .with_include_loader(IncludeLoader::custom(load))
        .build()?)
}

fn html(parsed: &acdc_parser::ParseResult, variant: HtmlVariant) -> Result<String, Error> {
    let converter = Converter::new_with_variant(Options::default(), ParserOptions::builder(), variant)?;
    let options = RenderOptions { embedded: true, ..RenderOptions::default() };
    Ok(converter.convert_to_string(parsed.document(), &options)?)
}

#[test]
fn an_include_draws_what_its_words_in_the_page_draw() -> Result<(), Error> {
    let (mut rows, mut wrong) = (0, Vec::new());
    for structure in STRUCTURES {
        for directive in DIRECTIVES {
            for held in HELD {
                let page = format!("{}\n", structure.replace('$', &format!("include::{directive}")));
                let files = HashMap::from([
                    ("held.py", (*held).to_owned()),
                    ("outer.adoc", "outer one\ninclude::held.py[lines=1;3]\nouter two".to_owned()),
                ]);
                let options = options(files)?;
                let parsed = parse(&page, &options)?;
                let flat = parse(parsed.preprocessed_source(), &options)?;
                for variant in [HtmlVariant::Standard, HtmlVariant::Semantic] {
                    rows += 1;
                    let (drawn, wanted) = (html(&parsed, variant)?, html(&flat, variant)?);
                    if drawn != wanted {
                        wrong.push(format!("{page:?}\n  held {held:?}\n  drawn  {drawn:?}\n  wanted {wanted:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {rows}, first\n{}", wrong.len(), wrong.iter().take(8).cloned().collect::<Vec<_>>().join("\n"));
    Ok(())
}
