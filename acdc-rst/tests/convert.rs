//! What the page draws of reStructuredText, and where each text of it is written.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use acdc_parser::SourcePositions;
use acdc_parser::ast::{BlockKind, InlineKind, StructuralRef};
use serde_json::Value;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Each construct in scope: its source and the outline of what it becomes.
const KINDS: &[(&str, &str, &str)] = &[
    ("paragraph", "One\ntwo\n\nThree\n", r#"paragraph("One\ntwo") paragraph("Three")"#),
    ("wrapped paragraph in an item", "* one\n  two\n", r#"unordered(listItem("one\ntwo"))"#),
    (
        "sections",
        "a\n\nOne\n===\n\nx\n\nTwo\n---\n\ny\n\nThree\n=====\n\nz\n",
        r#"paragraph("a") section1#one("One" paragraph("x") section2#two("Two" paragraph("y"))) section1#three("Three" paragraph("z"))"#,
    ),
    ("document title", "===\nDoc\n===\n\nx\n", r#"header("Doc") paragraph("x")"#),
    ("document title and subtitle", "Doc\n===\n\nSub\n---\n\nx\n", r#"header("Doc" "Sub" anchor[sub]) paragraph("x")"#),
    ("emphasis", "a *b* c\n", r#"paragraph("a " emphasis("b") " c")"#),
    ("strong", "a **b** c\n", r#"paragraph("a " strong("b") " c")"#),
    ("literal", "a ``b *c*`` d\n", r#"paragraph("a " code("b *c*") " d")"#),
    ("standard roles", ":strong:`strong` `x`:emphasis:\n", r#"paragraph(strong("strong") " " emphasis("x"))"#),
    ("embedded link", "`a <http://b.c>`_\n", r#"paragraph(link[http://b.c]("a") anchor[a])"#),
    ("bare link", "see http://b.c now\n", r#"paragraph("see " link[http://b.c]("http://b.c") " now")"#),
    ("named link", "`a b`_ c_\n\n.. _a b: http://q.r\n.. _c: http://s.t\n", r#"paragraph(link[http://q.r]("a b") " " link[http://s.t]("c"))"#),
    (
        "link to a section",
        "Go to Two_.\n\nTwo\n===\n\nx\n",
        r#"paragraph("Go to " link[#two]("Two") ".") section1#two("Two" paragraph("x"))"#,
    ),
    (
        "link to a label",
        "here_\n\n.. _here:\n\nText\n",
        r#"paragraph(link[#here]("here")) paragraph#here("Text")"#,
    ),
    ("inline target", "a _`b c` d `b c`_\n", r#"paragraph("a " anchor[b-c] "b c d " link[#b-c]("b c"))"#),
    (
        "bullet list",
        "* a\n\n  b\n\n  - c\n* d\n",
        r#"unordered(listItem("a" paragraph("b") unordered(listItem("c"))) listItem("d"))"#,
    ),
    ("numbered list", "3. a\n4. b\n", r#"ordered[3](listItem("a") listItem("b"))"#),
    (
        "definition list",
        "term : kind\n  def\n\n  more\n*t2*\n  d2\n",
        r#"dlist(term("term : kind") def("def" paragraph("more")) term(emphasis("t2")) def("d2"))"#,
    ),
    ("literal block", "Say::\n\n  x = 1\n\n    y\n\nend\n", r#"paragraph("Say:") listing("x = 1\n\n  y") paragraph("end")"#),
    ("literal block after a bare marker", "a\n\n::\n\n  b\n", r#"paragraph("a") listing("b")"#),
    ("literal block after a paragraph's own marker line", "words\n::\n\n  b\n", r#"paragraph("words") listing("b")"#),
    ("quoted literal block", "a::\n\n> b\n> c\n", r#"paragraph("a:") listing("> b\n> c")"#),
    ("code directive", ".. code:: python\n\n   python\n   x = 1\n", r#"listing[python]("python\nx = 1")"#),
    ("parsed literal", ".. parsed-literal::\n\n   a *b*\n   c\n", r#"listing("a " emphasis("b") "\nc")"#),
    (
        "block quote",
        "a\n\n   b *c*\n\n   -- Me\n",
        r#"paragraph("a") quote[Me](paragraph("b " emphasis("c")))"#,
    ),
    ("epigraph", ".. epigraph::\n\n   b\n", r#"quote(paragraph("b"))"#),
    ("image", ".. image:: a.png\n   :alt: An a\n", "image[a.png|An a]()"),
    ("image that links", ".. image:: a.png\n   :target: http://b.c\n", "image[a.png|>http://b.c]()"),
    ("note", ".. note:: a\n   b\n\n   * c\n", r#"note(paragraph("a\nb") unordered(listItem("c")))"#),
    (
        "every admonition",
        ".. tip:: a\n\n.. hint:: b\n\n.. important:: c\n\n.. attention:: d\n\n.. caution:: e\n\n.. warning:: f\n\n.. danger:: g\n\n.. error:: h\n",
        r#"tip(paragraph("a")) tip[hint](paragraph("b")) important(paragraph("c")) important[attention](paragraph("d")) caution(paragraph("e")) warning(paragraph("f")) warning[danger](paragraph("g")) warning[error](paragraph("h"))"#,
    ),
    ("warning", ".. warning::\n\n   a\n", r#"warning(paragraph("a"))"#),
    ("tip", ".. tip:: a\n", r#"tip(paragraph("a"))"#),
    ("important", ".. important:: a\n", r#"important(paragraph("a"))"#),
    ("caution", ".. caution:: a\n", r#"caution(paragraph("a"))"#),
    ("numbered code", ".. code::\n   :number-lines:\n\n   x\n", r#"listing("x")"#),
    ("code-block", ".. code-block:: python\n   :linenos:\n\n   x = 1\n", r#"listing[python]("x = 1")"#),
    ("code-block with a caption", ".. sourcecode:: c\n   :caption: Cap *it*\n\n   int x;\n", r#"listing[c]("Cap " emphasis("it") "int x;")"#),
    (
        "version notes",
        ".. versionadded:: 2.5\n   The *x* y.\n\n.. versionchanged:: 3.0\n\n.. deprecated:: 3.1 Use z.\n\n   More.\n\n   .. nosuch:: q\n",
        r#"note[versionadded](paragraph("Added in version 2.5: The " emphasis("x") " y.")) note[versionchanged](paragraph("Changed in version 3.0.")) note[deprecated](paragraph("Deprecated since version 3.1: Use z.") paragraph("More.") literal(".. nosuch:: q"))"#,
    ),
    ("version note without a paragraph", ".. versionremoved:: 4\n\n   * a\n", r#"note[versionremoved](paragraph("Removed in version 4: ") unordered(listItem("a")))"#),
    ("see also", ".. seealso:: a\n\n.. seealso::\n\n   b\n", r#"note[seealso](paragraph("a")) note[seealso](paragraph("b"))"#),
    // `only` alone may have a section in it, with text of the section around it after it.
    (
        "section in a directive",
        "x\n\nOne\n===\n\n.. only:: html\n\n   a\n\n   Sub\n   ---\n\n   b\n\nc\n",
        r#"paragraph("x") section1#one("One" literal(".. only:: html") paragraph("a") section2#sub("Sub" paragraph("b")) paragraph("c"))"#,
    ),
    ("rubric", ".. rubric:: N *it*\n", r#"paragraph(strong("N " emphasis("it")))"#),
    (
        "cross-reference roles",
        ":func:`a.b` :py:meth:`~a.B.c` :doc:`f/g` :ref:`t u <l>` :ref:`l` :kbd:`C+C` :samp:`r {f}` :command:`rm`\n",
        r#"paragraph(code("a.b()") " " code("c()") " f/g t u l " code("C") "+" code("C") " " code("r " emphasis("f")) " " code(strong("rm")))"#,
    ),
    (
        "cross-reference to a label",
        "a :ref:`l` b\n\n.. _l:\n\nOne\n===\n\nx\n",
        r#"paragraph("a " link[#l]("One") " b") section1#one("One" anchor[l] paragraph("x"))"#,
    ),
    (
        "object description",
        "See :func:`foo`.\n\n.. function:: foo(a, b=1) -> int\n   :async:\n\n   Does *x*.\n\n   .. method:: m()\n\n      deep\n",
        r#"paragraph("See " link[#foo](code("foo()")) ".") dlist(term[foo](code(".. function:: foo(a, b=1) -> int\n   :async:")) def("Does " emphasis("x") "." dlist(term[m](code(".. method:: m()")) def("deep"))))"#,
    ),
    (
        "simple table",
        "=====  =====\nA      B\n=====  =====\n1      *2*\n=====  =====\n",
        r#"table(header(cell(paragraph("A")) cell(paragraph("B"))) row(cell(paragraph("1")) cell(paragraph(emphasis("2")))))"#,
    ),
    (
        "grid table",
        "+---+---------+\n| c | b c     |\n| b | c       |\n+---+---------+\n| x::         |\n|             |\n|   1         |\n|     c       |\n+---+---------+\n",
        r#"table(row(cell(paragraph("c\nb")) cell(paragraph("b c\nc"))) row(cell[2x1](paragraph("x:") listing("1\n  c"))))"#,
    ),
    (
        "footnotes",
        "a [1]_ b [#]_ c [1]_\n\n.. [1] one *x*\n.. [#] two [1]_\n",
        r#"paragraph("a " footnote1("one " emphasis("x")) " b " footnote2("two " footnote1()) " c " footnote1())"#,
    ),
    (
        "footnotes the page would number otherwise",
        "a [2]_ b [1]_ c [3]_\n\n.. [1] one\n.. [2] two\n.. [3] three\n",
        r#"paragraph("a " anchor[footnote-reference-1] link[#footnote-2]("[2]") " b " footnote1("one") " c " anchor[footnote-reference-3] link[#footnote-3]("[3]")) dlist(term[footnote-2]("[2]") def("two")) dlist(term[footnote-3]("[3]") def("three"))"#,
    ),
    (
        "footnotes the text does not refer to",
        "a\n\n.. [1] never [2]_\n.. [2] in a note\n",
        r#"paragraph("a") dlist(term[footnote-1]("[1]") def("never " anchor[footnote-reference-1] link[#footnote-2]("[2]"))) dlist(term[footnote-2]("[2]") def("in a note"))"#,
    ),
    (
        "footnotes acdc's own model does not hold",
        "a [*]_ b [3]_\n\n.. [*] star\n.. [3] three\n\n   * l\n",
        r#"paragraph("a " anchor[footnote-reference-1] link[#footnote-1]("[*]") " b " anchor[footnote-reference-2] link[#footnote-2]("[3]")) dlist(term[footnote-1]("[*]") def("star")) dlist(term[footnote-2]("[3]") def("three" unordered(listItem("l"))))"#,
    ),
];

/// Texts of `KINDS` that nobody wrote, and what they stand on.
const MADE: &[(&str, &str)] = &[
    ("()", "`"),
    ("One", ":ref:`l`"),
    ("Added in version 2.5: ", ".. versionadded:: 2.5"),
    ("Changed in version 3.0.", ".. versionchanged:: 3.0"),
    ("Deprecated since version 3.1: ", ".. deprecated:: 3.1"),
    ("Removed in version 4: ", ".. versionremoved:: 4"),
];

/// Text whose bytes in the source are not simply its own.
const WRITTEN: &[&str] = &[
    "中文 *强调* 和 ``代码`` 😀 **粗 体** 完\n",
    "* 甲\n  乙 *丙*\n  丁\n\n  戊 😀\n",
    "a\r\nb *c*\r\nd\r\n\r\n* e\r\n  f\r\n\r\n.. note:: g\r\n   h\r\n",
    "a  \nb \t\n\n中文  \n*c*  \n",
    "a \\*b\\* c\\ d \\\\ e *f*\n",
    "\\*a then **b\\*c** d\n",
    "\u{feff}a *b*\n\nc\n",
    "=====  =====\n中     文 b\n=====  =====\n1      中\n=====  =====\n",
    "+------+-----+\n| 中文 | b   |\n| b    | 中  |\n+------+-----+\n",
    "a |s| b\n\n.. |s| replace:: sub *it*\n",
    "`a <http://a>`_ ``a``a *aa*a\n",
    ".. parsed-literal::\n\n   a\n     *b*\n\n   c\n",
];

/// Markup out of scope or not understood, which shows as it is written.
const UNKNOWN: &[&str] = &[
    ".. nosuch:: x\n",
    "a\n\n.. nosuch:: x\n   :opt: 1\n\n   Body *text*.\n\nb\n",
    "* a\n\n  .. nosuch:: x\n\n     y\n\n* .. nosuch:: z\n",
    ".. nosuch:: x\n\n.. nosuch:: y\n",
    "After :nosuch:`y` end.\n",
    ":nosuch:`y`\n",
    ".. include:: a.rst\n",
    ".. raw:: html\n\n   <b>x</b>\n",
    ".. note::\n",
    ".. image::\n",
    ".. image:: a.png\n   :bad: 1\n",
    ".. topic:: T\n\n   body\n\n   more\n",
    ".. math::\n\n   a^2\n\n\\ :math:`b_1` and `cited`\n",
    ".. role:: red\n\n.. class:: big\n\n.. contents::\n",
    ":field: list\n:two: x\n\n-a  option\n\n| line\n| block\n",
    ">>> doctest\n1\n\n----\n\nend\n",
    "a [CIT]_\n\n.. [CIT] cited\n",
    ".. automodule:: m\n   :members:\n\n   Body *t*.\n",
    ".. index:: a; b\n\n.. module:: m\n\n.. highlight:: c\n\ntext\n",
    ".. toctree::\n   :maxdepth: 2\n\n   a\n   b\n\nend\n",
    "See :guilabel:`&File` :menuselection:`A --> B` :abbr:`L (x)` :manpage:`ls(1)` |version|.\n",
    ".. glossary::\n\n   t\n      d *e*\n\n.. centered:: C\n",
    ".. function:: f(\n\n   Body.\n\n   :param a: the a\n   :returns: x\n",
    ".. header:: H\n\na\n",
    "Title\n==\n\nText `open and *half\n",
    "a\n b\n",
    "=====  ===\na      b\n=====  ==\n1      2\n=====  ===\n",
    "+---+---------------+\n| a | .. nosuch:: q |\n|   |               |\n|   | | line        |\n+---+---------------+\n",
];

/// The markup of each construct: its written characters no drawn text covers, blanks left out, read
/// off the rST by hand. A kind of `KINDS` must be here; a source of `UNKNOWN` is drawn whole unless
/// it is.
const MARKUP: &[(&str, &str)] = &[
    ("paragraph", ""),
    ("wrapped paragraph in an item", "*"),
    ("sections", "===---====="),
    ("document title", "======"),
    ("document title and subtitle", "===---"),
    ("emphasis", "**"),
    ("strong", "****"),
    ("literal", "````"),
    ("standard roles", ":strong:````:emphasis:"),
    ("embedded link", "`<http://b.c>`_"),
    ("bare link", ""),
    ("named link", "``__.._ab:http://q.r.._c:http://s.t"),
    ("link to a section", "_==="),
    ("link to a label", "_.._here:"),
    ("inline target", "_````_"),
    ("bullet list", "*-*"),
    ("numbered list", "3.4."),
    ("definition list", "**"),
    ("literal block", ":"),
    ("literal block after a bare marker", "::"),
    ("literal block after a paragraph's own marker line", "::"),
    ("quoted literal block", ":"),
    ("code directive", "..code::python"),
    ("parsed literal", "..parsed-literal::**"),
    ("block quote", "**--"),
    ("epigraph", "..epigraph::"),
    ("image", "..image::a.png:alt:"),
    ("image that links", "..image::a.png:target:http://b.c"),
    ("note", "..note::*"),
    ("every admonition", "..tip::..hint::..important::..attention::..caution::..warning::..danger::..error::"),
    ("warning", "..warning::"),
    ("tip", "..tip::"),
    ("important", "..important::"),
    ("caution", "..caution::"),
    ("numbered code", "..code:::number-lines:"),
    ("code-block", "..code-block::python:linenos:"),
    ("code-block with a caption", "..sourcecode::c:caption:**"),
    // A note's label stands on its directive.
    ("version notes", "**"),
    ("version note without a paragraph", "*"),
    ("see also", "..seealso::..seealso::"),
    ("section in a directive", "===---"),
    ("rubric", "..rubric::**"),
    // The `()` a role adds stands on its last backtick, a title it fetches on all of the role.
    ("cross-reference roles", ":func:`:py:meth:`~a.B.:doc:``:ref:`<l>`:ref:``:kbd:``:samp:`{}`:command:``"),
    ("cross-reference to a label", ".._l:==="),
    ("object description", ":func:`**"),
    ("simple table", "====================**=========="),
    ("grid table", "+---+---------+||||||+---+---------+|:|||||||+---+---------+"),
    ("footnotes", "[1]_[#]_[1]_..[1]**..[#][1]_"),
    ("footnotes the page would number otherwise", "_[1]__..[1]...."),
    ("footnotes the text does not refer to", ".._.."),
    ("footnotes acdc's own model does not hold", "__....*"),
    ("* a\n\n  .. nosuch:: x\n\n     y\n\n* .. nosuch:: z\n", "**"),
    (".. math::\n\n   a^2\n\n\\ :math:`b_1` and `cited`\n", "\\"),
];

/// Constructs whose own markup and content are hard to tell apart, with their markup.
const EDGES: &[(&str, &str)] = &[
    (".. class:: big\n\ntext\n", ""),
    (".. class:: big\n", ""),
    (".. role:: red\n", ""),
    (".. class:: big\n\n   inner *b*\n", "**"),
    (".. only:: html\n\n   a *b*\n", "**"),
    (".. versionadded:: 1 a\n   b\n\n   c\n", ""),
    ("+-----------------+---+\n| .. function:: f | c |\n+-----------------+---+\n", ""),
    ("+--------------------+---+\n| .. versionadded:: 2 | c |\n+--------------------+---+\n", ""),
    (".. table:: Cap *t*\n\n   === ===\n   a   b\n   === ===\n", "..table::**============"),
    (".. table::\n   :class: x\n\n   === ===\n   a   b\n   === ===\n", "..table:::class:x============"),
    (".. table:: Cap\n   :class: x\n\n   === ===\n   a   b\n   === ===\n", "..table:::class:x============"),
    (".. csv-table:: Cap\n\n   a,b\n", "..csv-table::,"),
    (".. [7] a\n.. [7] dup\n\nx [7]_\n", "...."),
    (".. note:: a\n   :class: k\n\n   b\n", "..note:::class:k"),
    (".. note::\n   :class: k\n\n   :strong:`b` c\n", "..note:::class:k:strong:``"),
    (".. pull-quote::\n\n   b\n\n   -- Me\n", "..pull-quote::--"),
    (":nosuch:`t`\n  d\n", ""),
    (".. a comment\n   more\n\n.. _t:\n\nx\n", "..acommentmore.._t:"),
    ("a |s| b\n\n.. |s| replace:: sub *it*\n", "..|s|replace::sub*it*"),
    ("|i| |i|\n\n.. |i| image:: i.png\n", "..|i|image::i.png"),
    ("a\n\n   b\n\n   -- Me\n\n   c\n\n   -- You\n      two\n\n   d\n", "----"),
    (".. epigraph::\n\n   b\n\n   -- Me\n\n   c\n", "..epigraph::--"),
    ("a p_ b\n\n.. _p: http://q.r\n\n.. target-notes::\n", ".._p:http://q.r"),
    ("a p_ b\n\n.. _p: http://q.r\n\n.. target-notes::\n   :class: k\n", ".._p:http://q.r"),
    (NOTES_OF_LATER_LINKS, "--.._p:http://q.r"),
    // What a cell does not draw cannot be told from its neighbours: the table is drawn as source.
    ("+----+---+\n| `a | c |\n| b` | d |\n+----+---+\n", ""),
    ("+--------------+---+\n| .. class:: k | c |\n|              |   |\n| a            |   |\n+--------------+---+\n", ""),
    ("+--------------+---+\n| * .. role:: k| c |\n+--------------+---+\n", ""),
    ("+--------------+---+\n| .. a comment | c |\n+--------------+---+\n", "+--------------+---+|..acomment||+--------------+---+"),
];

const NOTES_OF_LATER_LINKS: &str = "B\n-\n\n.. target-notes::\n\nC\n-\n\na p_ b\n\n.. _p: http://q.r\n";

/// Kinds rST allows at the edge of the page only: indented, their titles are errors and all of the
/// construct is drawn, as source, but for the markup given here.
const TITLED: &[(&str, &str)] =
    &[("sections", ""), ("document title", ""), ("document title and subtitle", ""), ("link to a section", ""), ("cross-reference to a label", ":ref:``.._l:"), ("section in a directive", "---"), (NOTES_OF_LATER_LINKS, ".._p:http://q.r")];

/// Containers: what opens one, the indentation of its body, its own markup, and what follows it.
const CONTAINERS: &[(&str, &str, usize, &str, &str)] = &[
    ("top level", "", 0, "", "end\n"),
    ("bullet item", "* ", 2, "*", "end\n"),
    ("numbered item", "1. ", 3, "1.", "end\n"),
    ("definition", "term\n   ", 3, "", "end\n"),
    ("block quote", "pre\n\n   ", 3, "", "end\n"),
    ("note", ".. note::\n\n   ", 3, "..note::", "end\n"),
    // Its label is drawn where it is written.
    ("footnote body", ".. [9]\n   ", 3, "..", "see [9]_\n"),
    ("section", "pre\n\nSec\n===\n\n", 0, "===", "end\n"),
];

fn samples() -> impl Iterator<Item = &'static str> {
    KINDS.iter().map(|&(_, source, _)| source).chain(WRITTEN.iter().copied()).chain(UNKNOWN.iter().copied())
}

fn page(source: &str) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(serde_json::to_value(acdc_rst::parse(source, None)?.document())?)
}

fn is_text(node: &Value) -> Option<&str> {
    node.get("value").and_then(Value::as_str).filter(|_| node.get("type").and_then(Value::as_str) == Some("string"))
}

fn list<'v>(node: &'v Value, field: &str) -> &'v [Value] {
    node.get(field).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn word<'v>(node: &'v Value, field: &str) -> &'v str {
    node.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// Neighbouring texts as one: where one is cut is `every_text_stands_where_it_is_written`'s to judge.
fn outlines<'v>(nodes: impl IntoIterator<Item = &'v Value>) -> Vec<String> {
    let mut out = Vec::new();
    let mut text = String::new();
    for node in nodes {
        if let Some(value) = is_text(node) {
            text.push_str(value);
            continue;
        }
        if !text.is_empty() {
            out.push(format!("{:?}", std::mem::take(&mut text)));
        }
        out.push(outline(node));
    }
    if !text.is_empty() {
        out.push(format!("{text:?}"));
    }
    out
}

fn outline(node: &Value) -> String {
    let name = word(node, "name");
    let metadata = node.get("metadata").unwrap_or(&Value::Null);
    let attribute = |field: &str| metadata.get("attributes").map_or_default(|all| word(all, field));
    let id = metadata.get("id").map_or_default(|id| format!("#{}", word(id, "id")));
    let written = |value: String| if value.is_empty() { value } else { format!("[{value}]") };
    let source = |field: &str| node.get(field).map_or_default(|to| word(to, "value"));
    let label = match name {
        "list" => format!("{}{}", word(node, "variant"), written(attribute("start").to_string())),
        "span" => word(node, "variant").to_string(),
        "admonition" => {
            let roles: Vec<&str> = list(metadata, "roles").iter().filter_map(Value::as_str).collect();
            format!("{}{}", word(node, "variant"), written(roles.join(" ")))
        }
        "section" => format!("section{}{id}", node.get("level").and_then(Value::as_u64).unwrap_or_default()),
        "ref" => format!("link[{}]", source("target")),
        "anchor" => return format!("anchor[{}]", word(node, "id")),
        "footnote" => format!("footnote{}", node.get("number").and_then(Value::as_u64).unwrap_or_default()),
        "listing" => format!("listing{}", written(attribute("language").to_string())),
        "quote" => format!("quote{}", written(outlines(list(metadata, "attribution")).concat().replace('"', ""))),
        "image" => {
            let link = attribute("link");
            let link = if link.is_empty() { String::new() } else { format!(">{link}") };
            format!("image[{}|{}{link}]", source("source"), outlines(list(node, "alt")).concat().replace('"', ""))
        }
        _ => format!("{name}{id}"),
    };
    let mut parts = Vec::new();
    for field in ["title", "principal", "inlines", "blocks"] {
        parts.extend(outlines(list(node, field)));
    }
    for item in list(node, "items") {
        if item.get("terms").is_none() {
            parts.push(outline(item));
            continue;
        }
        for term in list(item, "terms") {
            let anchors: Vec<&str> = list(term, "anchors").iter().map(|a| word(a, "id")).collect();
            parts.push(format!("term{}({})", written(anchors.join(" ")), outlines(list(term, "content")).join(" ")));
        }
        let body = item.get("definition").unwrap_or(item);
        parts.push(format!("def({})", [outlines(list(body, "principal")), outlines(list(body, "blocks"))].concat().join(" ")));
    }
    if let Some(table) = node.get("content").filter(|_| name == "table") {
        let row = |name: &str, row: &Value| {
            let cells = list(row, "columns").iter().map(|cell| {
                let span = |field| cell.get(field).and_then(Value::as_u64).unwrap_or(1);
                let spans = if (span("colspan"), span("rowspan")) == (1, 1) { String::new() } else { format!("[{}x{}]", span("colspan"), span("rowspan")) };
                format!("cell{spans}({})", outlines(list(cell, "content")).join(" "))
            });
            format!("{name}({})", cells.collect::<Vec<_>>().join(" "))
        };
        parts.extend(table.get("header").filter(|header| !header.is_null()).map(|header| row("header", header)));
        parts.extend(list(table, "rows").iter().map(|r| row("row", r)));
    }
    format!("{label}({})", parts.join(" "))
}

fn page_outline(page: &Value) -> String {
    let header = page.get("header").map(|header| {
        let titles = ["title", "subtitle"].map(|field| outlines(list(header, field)).join(" "));
        format!("header({})", titles.join(" ").trim_end())
    });
    header.into_iter().chain(outlines(list(page, "blocks"))).collect::<Vec<_>>().join(" ")
}

/// Every text of the page with where it says it stands.
fn texts<'v>(node: &'v Value, out: &mut Vec<(&'v str, [(usize, usize); 2])>) {
    if let Some(text) = is_text(node) {
        let edge = |n: usize| {
            let at = node.get("location").and_then(|at| at.get(n));
            let part = |field| at.and_then(|at| at.get(field)).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or_default();
            (part("line"), part("col"))
        };
        out.push((text, [edge(0), edge(1)]));
        return;
    }
    match node {
        Value::Array(nodes) => nodes.iter().for_each(|node| texts(node, out)),
        Value::Object(fields) => fields.values().for_each(|node| texts(node, out)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[test]
fn each_kind_becomes_its_acdc_block() -> TestResult {
    let mut wrong = Vec::new();
    for (kind, source, expected) in KINDS {
        let drawn = page_outline(&page(source)?);
        if drawn != *expected {
            wrong.push(format!("{kind}\n  expected {expected}\n  drawn    {drawn}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {} rows\n{}", wrong.len(), KINDS.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn every_text_stands_where_it_is_written() -> TestResult {
    let mut wrong = Vec::new();
    let mut rows = 0;
    for source in KINDS.iter().map(|&(_, source, _)| source).chain(WRITTEN.iter().copied()) {
        rows += 1;
        let parsed = acdc_rst::parse(source, None)?;
        let page = serde_json::to_value(parsed.document())?;
        let positions = SourcePositions::new(source);
        for inline in parsed.document().content_occurrences().flat_map(|field| field.content().inlines()) {
            let at = inline.location();
            for (absolute, place) in [(at.absolute_start(), at.start()), (at.absolute_end(), at.end())] {
                let byte = positions.byte(usize::try_from(place.line())?, usize::try_from(place.column())?);
                // acdc's two counts name a line break by its first blank or by its `\n`.
                let breaks = byte.and_then(|byte| source.get(byte..)).is_none_or(|rest| rest.starts_with('\n'));
                if !breaks && byte != Some(positions.input_byte(absolute)) {
                    wrong.push(format!("{source:?}: offset {absolute} is not line {} column {}", place.line(), place.column()));
                }
            }
        }
        let mut found = Vec::new();
        texts(&page, &mut found);
        if found.is_empty() && !source.contains("image::") {
            wrong.push(format!("{source:?}: no text"));
        }
        let mut seen = BTreeSet::new();
        for (text, [start, end]) in found {
            let written = positions.span(start, end).and_then(|at| source.get(at)).unwrap_or_default();
            // A substitution's text is written elsewhere: it stands at its reference.
            let made = MADE.iter().find(|(made, _)| *made == text).map(|&(_, at)| at).filter(|&at| at == written);
            let expected = if source.contains("|s|") && (text.contains("sub") || text == "it") { "|s|" } else { made.unwrap_or(text) };
            if written != expected && !written.contains('\\') {
                wrong.push(format!("{source:?}: {text:?} stands at {written:?}"));
            }
            if written.contains('\\') && !source.contains('\\') {
                wrong.push(format!("{source:?}: {text:?} stands at an escape"));
            }
            // Two texts written at one place would send a click on one to the other. The cells of a
            // row share its line breaks, and a note's text is drawn at its reference too.
            let row_break = text == "\n" && source.contains("+--");
            if expected == text && !row_break && !source.contains(".. [") && !seen.insert((start, end)) {
                wrong.push(format!("{source:?}: {text:?} shares its place"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong in {rows} rows\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

/// Part of a line of a document written piece by piece.
#[derive(Clone)]
enum Part {
    /// Drawn as it is written.
    Text(String),
    /// Not drawn.
    Markup(String),
    /// Drawn as the blanks to the next of docutils' tab stops, eight apart.
    Tab,
    /// Written so, drawn as another text.
    Stands(String, String),
}

fn drawn(text: &str) -> Part {
    Part::Text(text.to_owned())
}

fn mark(text: &str) -> Part {
    Part::Markup(text.to_owned())
}

/// A text drawn and the bytes that spell it.
type Spelled = (String, Range<usize>);

/// A document that knows where each of its texts is, because it wrote it there.
#[derive(Default)]
struct Written {
    source: String,
    texts: Vec<Spelled>,
    /// The characters of the line so far, its tabs as blanks: what a tab stop counts.
    column: usize,
    /// The columns they take on the page: a table's border counts these.
    width: usize,
}

impl Written {
    fn put(&mut self, text: &str) -> Range<usize> {
        let start = self.source.len();
        for c in text.chars() {
            self.source.push(c);
            let blanks = 8 - self.column % 8;
            (self.column, self.width) = if c == '\n' { (0, 0) } else if c == '\t' { (self.column + blanks, self.width + blanks) } else { (self.column + 1, self.width + rstx::column_width(c.encode_utf8(&mut [0; 4]))) };
        }
        start..self.source.len()
    }

    fn parts(&mut self, parts: &[Part]) {
        for part in parts {
            match part {
                Part::Markup(text) => drop(self.put(text)),
                Part::Text(text) => {
                    let at = self.put(text);
                    self.texts.push((text.clone(), at));
                }
                Part::Stands(written, text) => {
                    let at = self.put(written);
                    self.texts.push((text.clone(), at));
                }
                Part::Tab => {
                    let blanks = 8 - self.column % 8;
                    let start = self.source.len();
                    self.source.push('\t');
                    self.column += blanks;
                    self.width += blanks;
                    self.texts.push((" ".repeat(blanks), start..start + 1));
                }
            }
        }
    }

    /// How wide `parts` are after `before` columns.
    fn measure(before: usize, parts: &[Part]) -> usize {
        let mut line = Self { column: before, width: before, ..Self::default() };
        line.parts(parts);
        line.width - before
    }

    /// `lines`, each after `indent` blanks but the first, which `open` was written for.
    fn body(&mut self, indent: usize, lines: &[Vec<Part>]) {
        for (index, line) in lines.iter().enumerate() {
            if index > 0 && !line.is_empty() {
                self.put(&" ".repeat(indent));
            }
            self.parts(line);
            self.put("\n");
        }
    }
}

/// Where a run of lines can stand.
const HOLDERS: &[&str] = &["paragraph", "title", "grid cell", "simple cell", "item", "note", "definition"];

fn held(holder: &str, lines: &[Vec<Part>], defined: &[Vec<Part>]) -> Written {
    let mut page = Written::default();
    match holder {
        "title" => {
            page.parts(&[drawn("pre")]);
            page.put("\n\n");
            let (title, rest) = lines.split_at(1);
            page.body(0, title);
            page.put(&"=".repeat(title.iter().map(|line| Written::measure(0, line)).sum()));
            page.put("\n");
            page.body(0, rest);
        }
        "item" => {
            page.put("* ");
            page.body(2, lines);
        }
        "note" => {
            page.put(".. note::\n\n   ");
            page.body(3, lines);
        }
        "definition" => {
            page.parts(&[drawn("term")]);
            page.put("\n   ");
            page.body(3, lines);
        }
        "grid cell" => {
            let wide = lines.iter().map(|line| Written::measure(2, line)).max().unwrap_or_default();
            let border = format!("+{}+---+\n", "-".repeat(wide + 2));
            page.put(&border);
            for (index, line) in lines.iter().enumerate() {
                page.put("| ");
                page.parts(line);
                page.put(&" ".repeat(wide + 2 - page.width));
                page.put(" | ");
                page.parts(&[if index == 0 { drawn("r") } else { mark(" ") }]);
                page.put(" |\n");
            }
            page.put(&border);
        }
        "simple cell" => {
            let wide = lines.iter().map(|line| Written::measure(4, line)).max().unwrap_or_default();
            let border = format!("==  {}\n", "=".repeat(wide));
            page.put(&border);
            page.parts(&[drawn("r")]);
            page.put("   ");
            page.body(4, lines);
            page.put(&border);
        }
        _ => page.body(0, lines),
    }
    for line in defined {
        page.put("\n");
        page.parts(line);
        page.put("\n");
    }
    page
}

/// Texts line by line and as long as the source spells them in one stretch. A line break is no
/// text of its own: in a cell it stands beside its neighbours'.
fn stretches(source: &str, texts: Vec<Spelled>) -> Vec<Spelled> {
    let spells = |(text, at): &Spelled| source.get(at.clone()) == Some(text.as_str());
    let mut lines = Vec::new();
    for (text, at) in texts {
        if !spells(&(text.clone(), at.clone())) {
            lines.push((text, at));
            continue;
        }
        let mut start = at.start;
        for line in text.split('\n') {
            lines.push((line.to_owned(), start..start + line.len()));
            start += line.len() + 1;
        }
    }
    lines.retain(|(text, _)| !matches!(text.as_str(), "" | "\n"));
    lines.sort_by_key(|(_, at)| (at.start, at.end));
    let mut out: Vec<Spelled> = Vec::new();
    for line in lines {
        match out.last_mut() {
            Some(last) if last.1.end == line.1.start && spells(last) && spells(&line) => {
                last.0.push_str(&line.0);
                last.1.end = line.1.end;
            }
            _ => out.push(line),
        }
    }
    out
}

fn placed(source: &str, page: &Value) -> Vec<Spelled> {
    let positions = SourcePositions::new(source);
    let mut found = Vec::new();
    texts(page, &mut found);
    found.into_iter().map(|(text, [start, end])| (text.to_owned(), positions.span(start, end).unwrap_or_default())).collect()
}

/// Whether `text` at `written` is nobody's writing there: it stands on what it is drawn for.
fn stands_for(text: &str, written: &str) -> bool {
    MADE.iter().any(|&(made, on)| made == text && on == written)
        // A substitution.
        || written.starts_with('|') && written.ends_with('|')
        // The number or the sign of a footnote without one.
        || written.starts_with("[#") || written.starts_with("[*]")
        // The label of a version.
        || [".. version", ".. deprecated"].iter().any(|name| written.starts_with(name)) && text.contains(" in version ") | text.contains(" since version ")
        // The blank before a note of `target-notes`.
        || text == " " && written.ends_with('_')
        // Why a file was not read, on the first letter of its path.
        || ["Problems with \"include\"", "circular inclusion in \"include\""].iter().any(|why| text.starts_with(why)) && written.chars().count() == 1
}

/// Where siblings of the page are not in the order of the source, where one lies over the next or
/// out of what holds it, and where the source at a text does not spell it. What an include brought
/// in and a footnote's text, drawn at its reference, are apart.
fn misplaced(source: &str, page: &Value) -> Vec<String> {
    let mut wrong = Vec::new();
    let positions = SourcePositions::new(source);
    walk(source, &positions, page, None, &mut wrong);
    wrong
}

/// The bytes of `node`; none for what an include brought in.
fn bytes(positions: &SourcePositions<'_>, node: &Value) -> Option<Range<usize>> {
    let edge = |n: usize| {
        let at = node.get("location")?.get(n).filter(|at| at.get("file").is_none())?;
        let part = |field| at.get(field).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
        Some((part("line")?, part("col")?))
    };
    positions.span(edge(0)?, edge(1)?)
}

/// The text without rST's escapes, and without the blanks a cell or a block is indented by.
fn unescaped(written: &str) -> String {
    let mut out = String::new();
    let mut chars = written.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next().filter(|c| !c.is_whitespace()) } else { Some(c) });
    }
    out
}

fn walk(source: &str, positions: &SourcePositions<'_>, node: &Value, inside: Option<&Range<usize>>, wrong: &mut Vec<String>) {
    let at = bytes(positions, node);
    if let (Some(text), Some(at)) = (is_text(node), &at) {
        let written = source.get(at.clone()).unwrap_or_default();
        let made = stands_for(text, written);
        let blanks = written == "\t" && text.chars().all(|c| c == ' ') || text == "\n" && written.trim().is_empty();
        if written != text && !made && !blanks && unescaped(written) != text {
            wrong.push(format!("{text:?} stands at {written:?}"));
        }
        return;
    }
    let own = at.as_ref().or(inside);
    let fields: Vec<&Value> = match node {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => return,
        Value::Array(_) => vec![node],
        // A note's text is written at its definition, and drawn at its reference.
        Value::Object(_) if word(node, "name") == "footnote" => return,
        Value::Object(fields) => fields.iter().filter(|(field, _)| !matches!(field.as_str(), "location" | "metadata" | "anchors" | "footnotes")).map(|(_, value)| value).collect(),
    };
    for field in fields {
        let Value::Array(kids) = field else {
            walk(source, positions, field, own, wrong);
            continue;
        };
        let mut before: Option<(Range<usize>, &Value)> = None;
        for kid in kids {
            let name = |kid: &Value| is_text(kid).map_or_else(|| word(kid, "name").to_owned(), |text| format!("{text:?}"));
            if let Some(at) = bytes(positions, kid).filter(|_| word(kid, "name") != "anchor") {
                // The pieces of one substitution, or a link and the note `target-notes` makes for it,
                // stand on one place.
                let shared = source.get(at.clone()).is_some_and(|written| written.starts_with('|') && written.ends_with('|') || written.ends_with('_') && source.contains(".. target-notes::"));
                if let Some((last_at, last)) = &before
                    && at.start < last_at.end
                    && !(shared && at == *last_at)
                {
                    wrong.push(format!("{} at {}..{} over {}, which ends at {}", name(kid), at.start, at.end, name(last), last_at.end));
                }
                if let Some(own) = own.filter(|own| at.start < own.start || own.end < at.end) {
                    wrong.push(format!("{} at {}..{} out of {}..{}", name(kid), at.start, at.end, own.start, own.end));
                }
                before = Some((at, kid));
            }
            walk(source, positions, kid, own, wrong);
        }
    }
}

#[test]
fn siblings_stand_in_order_inside_what_holds_them() -> TestResult {
    // Every document this file reads, with what those of its kind are told by.
    let mut read: Vec<(String, String)> = Vec::new();
    let written = samples().chain(EDGES.iter().map(|&(source, _)| source)).chain(CUTS.iter().map(|&(source, _)| source));
    read.extend(written.map(|source| (source.to_owned(), source.to_owned())));
    for (name, source, _) in PLACES {
        read.extend([(*source).to_owned(), source.trim_end().to_owned(), source.replace('\n', "\r\n")].map(|source| ((*name).to_owned(), source)));
    }
    for source in samples() {
        read.extend(source.char_indices().map(|(at, _)| (source.to_owned(), source.get(..at).unwrap_or_default().to_owned())));
        for (_, open, indent, _, after) in CONTAINERS {
            read.extend(["", "zq\n\n"].map(|before| (source.to_owned(), contained(open, *indent, &format!("{before}{source}"), after))));
        }
    }
    read.extend(DIRECTIVES.iter().flat_map(|(names, rest, _)| names.iter().map(move |name| ((*name).to_owned(), format!("zq\n\n.. {name}::{rest}\n\nzq\n")))));
    read.extend(FORMS.iter().map(|(name, source, _)| ((*name).to_owned(), format!("zq\n\n{source}\n\nzq\n"))));
    read.extend(inline_pages().into_iter().map(|(kind, page)| (kind.rsplit(", ").skip(1).collect::<Vec<_>>().join(", "), page.source)));
    read.extend(literal_pages().into_iter().map(|(kind, page)| (kind.split(", ").take(2).collect::<Vec<_>>().join(", "), page.source)));
    let mut unlike = Unlike::default();
    let mut nowhere = Unlike::default();
    for (kind, source) in read {
        let page = page(&source)?;
        unlike.add(&kind, &source, &misplaced(&source, &page));
        nowhere.add(&kind, &source, &unplaced(&page));
    }
    for (kind, source, _) in INCLUDES {
        let page = serde_json::to_value(including(source)?.document())?;
        unlike.add(kind, source, &misplaced(source, &page));
        nowhere.add(kind, source, &unplaced(&page));
    }
    unlike.judge(9000);
    nowhere.judge(9000);
    Ok(())
}

/// What the page draws without telling where it stands.
fn unplaced(node: &Value) -> Vec<String> {
    let inner = match node {
        Value::Array(nodes) => nodes.iter().collect(),
        Value::Object(fields) => fields.values().collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Vec::new(),
    };
    let line = |n: usize| node.get("location")?.get(n)?.get("line")?.as_u64();
    let nowhere = |n| line(n).is_none_or(|line| line == 0);
    // An address is not drawn.
    let drawn = node.get("type").is_some_and(|kind| kind != "url" && kind != "path" && kind != "name");
    let own = (drawn && (nowhere(0) || nowhere(1))).then(|| format!("no place: {node}"));
    own.into_iter().chain(inner.into_iter().flat_map(unplaced)).collect()
}

/// Rows drawn otherwise than written, by what they have in common, one of each shown.
#[derive(Default)]
struct Unlike {
    rows: usize,
    kinds: BTreeMap<String, (usize, String)>,
}

impl Unlike {
    fn add(&mut self, kind: &str, source: &str, wrong: &[String]) {
        self.rows += 1;
        if !wrong.is_empty() {
            self.kinds.entry(kind.to_owned()).or_insert_with(|| (0, format!("{source:?}\n    {}", wrong.join("\n    ")))).0 += 1;
        }
    }

    fn check(&mut self, kind: &str, page: Written) -> TestResult {
        let source = page.source;
        let expected = stretches(&source, page.texts);
        let found = stretches(&source, placed(&source, &serde_json::to_value(acdc_rst::parse(&source, None)?.document())?));
        let shown = |texts: &[Spelled], others: &[Spelled]| texts.iter().filter(|text| !others.contains(text)).map(|(text, at)| format!("{text:?}@{}..{}", at.start, at.end)).collect::<Vec<_>>().join(" ");
        let wrong = if found == expected { Vec::new() } else { vec![format!("written {}", shown(&expected, &found)), format!("drawn   {}", shown(&found, &expected))] };
        self.add(kind, &source, &wrong);
        Ok(())
    }

    fn judge(self, at_least: usize) {
        assert!(self.rows >= at_least, "fixture control: {} rows", self.rows);
        let wrong: usize = self.kinds.values().map(|(count, _)| count).sum();
        let kinds: Vec<String> = self.kinds.iter().map(|(kind, (count, first))| format!("{count} x {kind}\n    {first}")).collect();
        assert!(wrong == 0, "{wrong} of {} rows, {} kinds\n{}", self.rows, kinds.len(), kinds.join("\n"));
    }
}

/// Each inline form around `word`, or around `word`, a tab and `b`: its name, its parts, and what it
/// needs defined.
fn forms(word: &str, tab: bool) -> Vec<(&'static str, Vec<Part>, Vec<Part>)> {
    let words = if tab { vec![drawn(word), Part::Tab, drawn("b")] } else { vec![drawn(word)] };
    let written = if tab { format!("{word}\tb") } else { word.to_owned() };
    // A name is the same with one blank for the tab.
    let name = written.replace('\t', " ");
    let around = |open: Part, close: Part| [vec![open], words.clone(), vec![close]].concat();
    let marked = |open: &str, close: &str| around(mark(open), mark(close));
    let shown = |open: &str, close: &str| around(drawn(open), drawn(close));
    let definition = ".. |s| replace:: ";
    let mut replaced = Written::default();
    replaced.put(definition);
    replaced.parts(&words);
    let replaced: String = replaced.texts.iter().map(|(text, _)| text.as_str()).collect();
    let mut forms = vec![
        ("plain words", words.clone(), vec![]),
        ("emphasis", marked("*", "*"), vec![]),
        ("strong", marked("**", "**"), vec![]),
        ("literal", marked("``", "``"), vec![]),
        ("known role", marked(":code:`", "`"), vec![]),
        // Shown as they are written.
        ("interpreted text", shown("`", "`"), vec![]),
        ("unknown role", shown(":nosuch:`", "`"), vec![]),
        ("unclosed mark", shown("*", ""), vec![]),
        ("citation reference", vec![drawn("[CIT]_")], vec![drawn(&format!(".. [CIT] {written}"))]),
        ("reference", marked("`", "`_"), vec![mark(&format!(".. _{name}: http://q.r"))]),
        ("embedded link", marked("`", " <http://q.r>`_"), vec![]),
        ("target", marked("_`", "`"), vec![]),
        ("footnote reference", vec![mark("[1]_")], [vec![mark(".. [1] ")], words.clone()].concat()),
        ("substitution", vec![Part::Stands("|s|".to_owned(), replaced)], vec![mark(&format!("{definition}{written}"))]),
    ];
    if tab {
        forms.push(("substitution's name", vec![Part::Stands(format!("|{written}|"), "q".to_owned())], vec![mark(&format!(".. |{name}| replace:: q"))]));
    }
    forms
}

/// The lines around an inline form, by where a tab is in them.
fn tabbed(form: &[Part]) -> Vec<(&'static str, Vec<Vec<Part>>)> {
    let around = |before: &[Part], after: &[Part]| [before, form, after].concat();
    vec![
        ("no tab", vec![around(&[drawn("aa ")], &[drawn(" zz")])]),
        ("a tab before", vec![around(&[drawn("aa"), Part::Tab], &[drawn(" zz")])]),
        ("a tab before, a word between", vec![around(&[drawn("aa"), Part::Tab, drawn("bb ")], &[drawn(" zz")])]),
        ("a tab after", vec![around(&[drawn("aa ")], &[Part::Tab, drawn("zz")])]),
        ("a tab on both sides", vec![around(&[drawn("aa"), Part::Tab], &[Part::Tab, drawn("zz")])]),
        ("a tab on the next line", vec![around(&[drawn("aa ")], &[drawn(" zz")]), vec![drawn("mm"), Part::Tab, drawn("nn")]]),
        ("a tab on the line before", vec![vec![drawn("mm"), Part::Tab, drawn("nn")], around(&[drawn("aa ")], &[drawn(" zz")])]),
    ]
}

const WORDS: &[&str] = &["one", "词语", "😀x"];

#[test]
fn every_inline_stands_where_it_is_written() -> TestResult {
    let mut unlike = Unlike::default();
    for (kind, page) in inline_pages() {
        unlike.check(&kind, page)?;
    }
    unlike.judge(5000);
    Ok(())
}

#[test]
fn every_literal_stands_where_it_is_written() -> TestResult {
    let mut unlike = Unlike::default();
    for (kind, page) in literal_pages() {
        unlike.check(&kind, page)?;
    }
    unlike.judge(600);
    Ok(())
}

fn inline_pages() -> Vec<(String, Written)> {
    let mut pages = Vec::new();
    for word in WORDS {
        let inside = |tab: bool| forms(word, tab).into_iter().map(move |form| (tab, form));
        for (inside, (form, parts, defined)) in inside(false).chain(inside(true)) {
            for (tab, lines) in tabbed(&parts) {
                // One inside: alone, and with others around it.
                let tab = match (inside, tab) {
                    (false, _) => tab,
                    (true, "no tab") => "a tab inside",
                    (true, "a tab on both sides") => "a tab inside and on both sides",
                    (true, _) => continue,
                };
                for holder in HOLDERS.iter().filter(|holder| **holder != "title" || lines.len() == 1) {
                    for tail in [false, true] {
                        let mut lines = lines.clone();
                        if tail {
                            lines.extend([vec![], vec![drawn("tail")]]);
                        }
                        let defined = if defined.is_empty() { Vec::new() } else { vec![defined.clone()] };
                        pages.push((format!("{tab}: {form}, {holder}"), held(holder, &lines, &defined)));
                    }
                }
            }
        }
    }
    pages
}

fn literal_pages() -> Vec<(String, Written)> {
    let indented = |lines: &[Vec<Part>]| lines.iter().map(|line| if line.is_empty() { Vec::new() } else { [&[mark("   ")], line.as_slice()].concat() }).collect::<Vec<_>>();
    let mut pages = Vec::new();
    for word in WORDS {
        let marked = vec![drawn("a "), mark("*"), drawn(word), mark("*"), drawn(" b")];
        let bodies = |second: Vec<Part>| {
            [
                ("one line", vec![vec![drawn(word)]]),
                ("two lines", vec![vec![drawn(word)], second.clone()]),
                ("a blank line and a deeper one", vec![second.clone(), vec![], vec![drawn(&format!("  {word}"))], vec![drawn("last")]]),
                ("a first line deeper by a tab", vec![vec![Part::Tab, drawn(word)], second.clone()]),
                ("a line deeper by two tabs, one inside", vec![second, vec![Part::Tab, Part::Tab, drawn(word), Part::Tab, drawn("b")], vec![drawn("last")]]),
            ]
        };
        for (form, head, second) in [
            ("::", vec![drawn("Say:"), mark(":")], vec![drawn("x = 1")]),
            ("code", vec![mark(".. code:: python")], vec![drawn("x = 1")]),
            ("code-block", vec![mark(".. code-block:: python")], vec![drawn("x = 1")]),
            ("parsed-literal", vec![mark(".. parsed-literal::")], marked),
        ] {
            for (size, body) in bodies(second) {
                for holder in HOLDERS.iter().filter(|holder| **holder != "title") {
                    for tail in [0, 1, 2] {
                        let mut lines = [vec![head.clone(), vec![]], indented(&body)].concat();
                        for _ in 0..tail {
                            lines.extend([vec![], vec![drawn("tail")]]);
                        }
                        pages.push((format!("{form}, {holder}, {size}, {tail} after it"), held(holder, &lines, &[])));
                    }
                }
            }
        }
    }
    pages
}

/// Texts the source does not spell in one stretch, with each piece and its place, read off the
/// source by hand: an escaped blank is in no piece, a tab is a piece of its own.
const CUTS: &[(&str, &str)] = &[
    ("c\\ d\n", r#""c"@1:1-1:1 "d"@1:4-1:4"#),
    ("中\\ 😀x\\ \\ y\n", r#""中"@1:1-1:1 "😀x"@1:4-1:5 "y"@1:10-1:10"#),
    ("a\\*b\\ c\n", r#""a*b"@1:1-1:4 "c"@1:7-1:7"#),
    ("* a\n  b\\ c\n", r#""a\n"@1:3-1:4 "b"@2:3-2:3 "c"@2:6-2:6"#),
    ("a\\\nb\n", r#""a"@1:1-1:1 "b"@2:1-2:1"#),
    ("*a*\\ b\\ c\n", r#""a"@1:2-1:2 "b"@1:6-1:6 "c"@1:9-1:9"#),
    ("ab\tc d\n", r#""ab"@1:1-1:2 "      "@1:3-1:3 "c d"@1:4-1:6"#),
    (":func:`a.b`\n", r#""a.b"@1:8-1:10 "()"@1:11-1:11"#),
    (":meth:`~b.b`\n", r#""b"@1:11-1:11 "()"@1:12-1:12"#),
    (":kbd:`C+C`\n", r#""C"@1:7-1:7 "+"@1:8-1:8 "C"@1:9-1:9"#),
    (":ref:`t\nu <l>`\n", r#""t\nu"@1:7-2:1"#),
    (":file:`a/{b}/a`\n", r#""a/"@1:8-1:9 "b"@1:11-1:11 "/a"@1:13-1:14"#),
    (".. versionadded:: 2 中\n", r#""Added in version 2: "@1:1-1:19 "中"@1:21-1:21"#),
    ("::\n\n  a\tb\n  c\n", r#""a"@3:3-3:3 "     "@3:4-3:4 "b\n"@3:5-3:6 "c"@4:3-4:3"#),
];

#[test]
fn a_text_is_cut_where_the_source_stops_spelling_it() -> TestResult {
    let mut wrong = Vec::new();
    for (source, expected) in CUTS {
        let page = page(source)?;
        let mut found = Vec::new();
        texts(&page, &mut found);
        let drawn: Vec<String> = found.iter().map(|(text, [start, end])| format!("{text:?}@{}:{}-{}:{}", start.0, start.1, end.0, end.1)).collect();
        if drawn.join(" ") != *expected {
            wrong.push(format!("{source:?}\n  expected {expected}\n  found    {}", drawn.join(" ")));
        }
    }
    assert!(wrong.is_empty(), "{} of {} rows\n{}", wrong.len(), CUTS.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn unknown_markup_shows_its_source() -> TestResult {
    let mut wrong = Vec::new();
    for source in UNKNOWN {
        let page = page(source)?;
        let mut found = Vec::new();
        texts(&page, &mut found);
        found.sort_by_key(|&(_, at)| at);
        let shown: String = found.iter().flat_map(|(text, _)| text.chars()).filter(|c| !c.is_whitespace()).collect();
        // The page draws an item's bullet itself, and an escaped blank is nothing.
        let written: String = source.replace("* ", "").replace("\\ ", "").chars().filter(|c| !c.is_whitespace()).collect();
        if shown != written {
            wrong.push(format!("{source:?}\n  shown {shown:?}\n  page  {}", page_outline(&page)));
        }
    }
    assert!(wrong.is_empty(), "{} of {} rows\n{}", wrong.len(), UNKNOWN.len(), wrong.join("\n"));
    Ok(())
}

/// The written characters no drawn text covers, and those two cover, blanks left out.
fn coverage(source: &str) -> Result<(String, String), Box<dyn std::error::Error>> {
    let page = page(source)?;
    let positions = SourcePositions::new(source);
    let mut found = Vec::new();
    texts(&page, &mut found);
    let mut covered = vec![0; source.len()];
    for (text, [start, end]) in found {
        let at = positions.span(start, end).unwrap_or_default();
        // Text written elsewhere or nowhere (a substitution's, a note rstx makes) stands at the
        // reference it is drawn for, beside the reference's own text.
        let spelled = source.get(at.clone()).is_some_and(|written| written == text || written.contains('\\'));
        for times in covered.get_mut(at).into_iter().flatten() {
            *times = if spelled { *times + 1 } else { (*times).max(1) };
        }
    }
    let written = |wanted: fn(i32) -> bool| source.char_indices().filter(|&(at, c)| !c.is_whitespace() && covered.get(at).copied().is_some_and(wanted)).map(|(_, c)| c).collect();
    Ok((written(|times| times == 0), written(|times| times > 1)))
}

fn contained(open: &str, indent: usize, body: &str, after: &str) -> String {
    let mut source = open.to_owned();
    for (index, line) in body.split_inclusive('\n').enumerate() {
        let blanks = if index == 0 || line == "\n" { 0 } else { indent };
        source.push_str(&" ".repeat(blanks));
        source.push_str(line);
    }
    source.push('\n');
    source.push_str(after);
    source
}

/// Each construct first in each container and after a paragraph of it: what is written there is
/// drawn once, or is markup by the tables above, which know nothing of the crate.
#[test]
fn a_container_shows_each_thing_written_in_it_once() -> TestResult {
    let of = |table: &[(&str, &'static str)], key: &str| table.iter().find(|(name, _)| *name == key).map(|&(_, markup)| markup);
    let mut constructs = Vec::new();
    for (kind, source, _) in KINDS {
        constructs.push((*source, of(MARKUP, kind).ok_or(*kind)?, of(TITLED, kind)));
    }
    constructs.extend(UNKNOWN.iter().map(|&source| (source, of(MARKUP, source).unwrap_or_default(), None)));
    constructs.extend(EDGES.iter().map(|&(source, markup)| (source, markup, of(TITLED, source))));
    let (mut rows, mut wrong) = (0, Vec::new());
    for (container, open, indent, own, after) in CONTAINERS {
        for (construct, markup, titled) in &constructs {
            let markup = titled.filter(|_| *indent > 0).unwrap_or(markup);
            for before in ["", "zq\n\n"] {
                rows += 1;
                let source = contained(open, *indent, &format!("{before}{construct}"), after);
                let (undrawn, twice) = coverage(&source)?;
                let mut expected = vec![format!("{own}{markup}")];
                if *container == "footnote body" {
                    // Its label and reference are drawn, or, as acdc's own note, both are markup.
                    expected = vec![format!("{own}{markup}_"), format!("..[9]{markup}[9]_")];
                }
                if !expected.contains(&undrawn) || !twice.is_empty() {
                    wrong.push(format!("{container}: {source:?}\n  undrawn  {undrawn:?}\n  expected {expected:?}\n  twice    {twice:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {rows} combinations\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

/// Tables and sections with the place of each cell, section and heading, read off the source by
/// hand: line and column of the first and last character, or one place for an empty cell.
const PLACES: &[(&str, &str, &str)] = &[
    ("grid", "+---+---+\n| a |   |\n+---+---+\n|   | b |\n+---+---+\n", "2:3-2:3 2:6 4:2 4:7-4:7"),
    ("grid, wide characters", "+----+---+\n| 中 |   |\n+----+---+\n", "2:3-2:3 2:6"),
    (
        "grid, cells of several lines, rows and columns",
        "+---+---+\n| a | b |\n| c |   |\n+---+---+\n|   | d |\n|   +---+\n|   |   |\n+---+---+\n| x     |\n+-------+\n",
        "2:3-3:3 2:7-2:7 5:2 5:7-5:7 7:6 9:3-9:3",
    ),
    (
        "grid with a head and a table in a cell",
        "+-------+---+\n|+---+  |   |\n|| a |  |   |\n|+---+  |   |\n+=======+===+\n|       | b |\n+-------+---+\n",
        "2:2-4:6 3:4-3:4 2:10 6:2 6:11-6:11",
    ),
    ("grid in a list item", "* a\n\n  +---+---+\n  | b |   |\n  +---+---+\n", "4:5-4:5 4:8"),
    (
        "grid, a bar in the text under a corner",
        "+---+---+---+\n| 1 | 2 |   |\n+---+---+---+\n| x | a |b  |\n|   |       |\n+---+---+---+\n|   | c |   |\n+---+---+---+\n",
        "2:3-2:3 2:7-2:7 2:10 4:3-4:3 4:7-4:10 7:2 7:7-7:7 7:10",
    ),
    ("grid with nothing in it", "+---+---+\n|   |   |\n+---+---+\n", "2:2 2:6"),
    ("grid with its widths given", ".. table::\n   :widths: 1 9\n\n   +---+---+\n   |   | b |\n   +---+---+\n", "5:5 5:10-5:10"),
    (
        "simple",
        "===  ===  ===\nA         C\n===  ===  ===\n1    2\n中   x\n===  ===  ===\n",
        "2:1-2:1 2:6 2:11-2:11 4:1-4:1 4:6-4:6 4:7 5:1-5:1 5:5-5:5 5:6",
    ),
    ("simple with an empty row", "x\n\n===  ===\n\n===  ===\na    b\n===  ===\n", "3:1 3:1 6:1-6:1 6:6-6:6"),
    ("simple, a cell of two columns", "===  ===  ===\na         b\n--------  ---\n1         2\n===  ===  ===\n", "2:1-2:1 2:11-2:11 4:1-4:1 4:6 4:11-4:11"),
    (
        "list-table",
        ".. list-table:: T\n   :header-rows: 1\n\n   * - A\n     -\n   * -\n     - 中\n\n       b\n",
        "4:8-4:8 5:7 6:7 7:8-9:8",
    ),
    (
        "csv-table",
        ".. csv-table:: T\n   :header: N,,\"c, d\"\n\n   1,,\"x, y\"\n   ,2\n   \"中\",,\n   ,,\n   3,\"\",4\n",
        "2:13-2:13 2:15 2:17-2:20 4:4-4:4 4:6 4:7-4:12 5:4 5:5-5:5 5:6 6:4-6:6 6:8 6:9 7:4 7:5 7:6 8:4-8:4 8:6 8:9-8:9",
    ),
    ("csv-table ending in an empty cell", ".. csv-table::\n\n   中,\n", "3:4-3:4 3:6"),
    ("list-table ending in an empty cell", ".. list-table::\n\n   * - 中\n     -\n", "3:8-3:8 4:7"),
    ("csv-table with its own delimiter", ".. csv-table::\n   :delim: ;\n\n   1,2;;3\n", "4:4-4:6 4:8 4:9-4:9"),
    (
        "sections",
        "===\nOne\n===\n\nx\n\nTwo\n---\n\n* a\n* 中\n\n===\nSix\n===\n",
        "section 1:1-11:3 heading 1:1-3:3 section 7:1-11:3 heading 7:1-8:3 section 13:1-15:3 heading 13:1-15:3",
    ),
];

#[test]
fn every_cell_and_heading_stands_where_it_is_written() -> TestResult {
    let place = |at: acdc_parser::ast::LocationRef<'_>| {
        let start = format!("{}:{}", at.start().line(), at.start().column());
        if at.absolute_end() < at.absolute_start() { start } else { format!("{start}-{}:{}", at.end().line(), at.end().column()) }
    };
    let mut wrong = Vec::new();
    for (name, source, expected) in PLACES {
        for source in [(*source).to_owned(), source.trim_end().to_owned(), source.replace('\n', "\r\n")] {
            let parsed = acdc_rst::parse(&source, None)?;
            let mut found = Vec::new();
            for node in parsed.document().descendants() {
                if let StructuralRef::TableCell(cell) = node {
                    let at = place(cell.location());
                    // Typing on the line above a table leaves the table as it was.
                    if cell.location().end().line() < cell.location().start().line() {
                        wrong.push(format!("{name}: the cell at {at} ends on the line before it"));
                    }
                    if Some(place(cell.spec_location()).as_str()) != at.split('-').next() {
                        wrong.push(format!("{name}: the cell at {at} opens at {}", place(cell.spec_location())));
                    }
                    found.push(at);
                } else if let StructuralRef::Block(block) = node
                    && let BlockKind::Section(section) = block.kind()
                {
                    found.push(format!("section {} heading {}", place(block.location()), place(section.heading_location())));
                }
            }
            if found.join(" ") != *expected {
                wrong.push(format!("{name}: {source:?}\n  expected {expected}\n  found    {}", found.join(" ")));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

/// The files `doc/main.rst` can include.
const FILES: &[(&str, &str)] = &[
    ("doc/part.rst", "Part *one*.\n\n* item\n"),
    ("doc/long.rst", "Long\n====\n\nMany words, far more of them than the page that includes this file holds itself, 中 😀 and on.\n\n.. include:: sub/deep.rst\n"),
    ("doc/sub/deep.rst", "Deep.\n\n.. include:: ../lines.txt\n   :start-line: 3\n"),
    ("doc/lines.txt", "zero\none\ntwo\n\nthree\n\nSTOP four\n"),
    ("doc/code.py", "x = 1\n  y\n"),
    ("doc/defs.rst", ".. [#n] A *noted* thing.\n.. _site: http://a.b\n.. |it| replace:: some words\n"),
    ("doc/noted.rst", "Said [1]_ here_.\n\n.. [1] Below.\n\n.. _here: http://c.d\n"),
    ("doc/table.rst", "== ==\na  b\n== ==\nc  |s|\n== ==\n\n.. |s| replace:: sub\n"),
    ("doc/ring.rst", "Ring.\n\n.. include:: ring2.rst\n"),
    ("doc/ring2.rst", "Back.\n\n.. include:: ring.rst\n"),
    ("doc/undrawn.rst", "Before.\n\n.. unknown:: thing\n\n   body\n\n:field: said\n\n.. function:: f(x)\n\n   Does.\n\nA :math:`x+y` end.\n"),
    ("doc/broken.rst", "Before.\n\n.. include:: gone.rst\n"),
    ("doc/quiet.rst", ".. a comment\n"),
    ("doc/crlf.rst", "One\r\ntwo.\r\n\r\n.. unknown:: thing\r\n\r\n   body\r\n\r\nEnd.\r\n"),
    ("doc/marked.rst", "\u{feff}.. unknown:: thing\n\nEnd.\n"),
    ("doc/tabs.rst", ".. unknown::\tthing\n\n\t中 body\n\nA :math:`x\ty` end.\n"),
    ("doc/feeds.rst", "One.\n\x0c\n.. unknown:: a\x0bb\n\nEnd.\n"),
    ("doc/separated.rst", "One\u{2028}\ttwo.\n\n.. unknown::\tthing\n"),
    ("doc/celled.rst", "+-----------------------+---+\n| .. include:: part.rst | z |\n+-----------------------+---+\n"),
];

/// A document at `doc/main.rst` and the outline of it with what it includes.
const INCLUDES: &[(&str, &str, &str)] = &[
    ("text", "a\n\n.. include:: part.rst\n\nb\n", r#"paragraph("a") paragraph("Part " emphasis("one") ".") unordered(listItem("item")) paragraph("b")"#),
    ("in an item", "* a\n\n  .. include:: part.rst\n\n* b\n", r#"unordered(listItem("a" paragraph("Part " emphasis("one") ".") unordered(listItem("item"))) listItem("b"))"#),
    ("twice", ".. include:: part.rst\n\n.. include:: part.rst\n   :end-before: *\n", r#"paragraph("Part " emphasis("one") ".") unordered(listItem("item")) paragraph("Part")"#),
    (
        "a section and one inside it",
        "a\n\n.. include:: long.rst\n\nb\n",
        r#"paragraph("a") section1#long("Long" paragraph("Many words, far more of them than the page that includes this file holds itself, 中 😀 and on.") paragraph("Deep.") paragraph("three") paragraph("STOP four") paragraph("b"))"#,
    ),
    ("some lines", ".. include:: lines.txt\n   :start-line: 1\n   :end-before: STOP\n", r#"paragraph("one\ntwo") paragraph("three")"#),
    ("literal", "a\n\n.. include:: code.py\n   :literal:\n", r#"paragraph("a") listing("x = 1\n  y\n")"#),
    ("code", ".. include:: code.py\n   :code: python\n\nb\n", r#"listing[python]("x = 1\n  y") paragraph("b")"#),
    (
        "a note, a target and a substitution defined there",
        "a [#n]_ site_ |it|.\n\n.. include:: defs.rst\n",
        r#"paragraph("a " footnote1("A " emphasis("noted") " thing.") " " link[http://a.b]("site") " some words.")"#,
    ),
    ("a note and a target used there", ".. include:: noted.rst\n", r#"paragraph("Said " footnote1("Below.") " " link[http://c.d]("here") ".")"#),
    ("table", ".. include:: table.rst\n\nb\n", r#"table(header(cell(paragraph("a")) cell(paragraph("b"))) row(cell(paragraph("c")) cell(paragraph("sub")))) paragraph("b")"#),
    (
        "a missing file",
        "a\n\n.. include:: gone.rst\n\nb\n",
        r#"paragraph("a") literal("Problems with \"include\" directive path:\nCannot be read: doc/gone.rst." ".. include:: gone.rst") paragraph("b")"#,
    ),
    (
        "a missing file in an included one",
        ".. include:: broken.rst\n",
        r#"paragraph("Before.") literal("Problems with \"include\" directive path:\nCannot be read: doc/gone.rst." ".. include:: gone.rst")"#,
    ),
    (
        "itself",
        ".. include:: main.rst\n",
        r#"literal("circular inclusion in \"include\" directive:\ndoc/main.rst\n> doc/main.rst" ".. include:: main.rst")"#,
    ),
    (
        "a ring",
        ".. include:: ring.rst\n",
        r#"paragraph("Ring.") paragraph("Back.") literal("circular inclusion in \"include\" directive:\ndoc/ring.rst\n> doc/ring2.rst\n> doc/ring.rst\n> doc/main.rst" ".. include:: ring.rst")"#,
    ),
    (
        "what is not drawn shows its source",
        ".. include:: undrawn.rst\n",
        r#"paragraph("Before.") literal(".. unknown:: thing\n\n   body") literal(":field: said") dlist(term[f](code(".. function:: f(x)")) def("Does.")) paragraph("A :math:`x+y` end.")"#,
    ),
    (
        "first in a quote",
        "a\n\n  .. include:: gone.rst\n\nb\n\n  .. include:: part.rst\n     :end-before: *\n",
        r#"paragraph("a") quote(literal("Problems with \"include\" directive path:\nCannot be read: doc/gone.rst." ".. include:: gone.rst")) paragraph("b") quote(paragraph("Part"))"#,
    ),
    ("nothing drawn", "a\n\n.. include:: quiet.rst\n\nb\n", r#"paragraph("a") paragraph("b")"#),
    ("lines that end in CR LF", ".. include:: crlf.rst\n", r#"paragraph("One\ntwo.") literal(".. unknown:: thing\n\n   body") paragraph("End.")"#),
    ("a byte order mark", ".. include:: marked.rst\n", r#"literal(".. unknown:: thing") paragraph("End.")"#),
    // A tab within a line of words is drawn as the blanks it is read as.
    ("tabs written directly", ".. unknown::\tthing\n\n\t中 body\n\nA :math:`x\ty` end.\n", r#"literal(".. unknown::\tthing\n\n\t中 body") paragraph("A :math:`x      y` end.")"#),
    ("tabs", ".. include:: tabs.rst\n", r#"literal(".. unknown::\tthing\n\n\t中 body") paragraph("A :math:`x      y` end.")"#),
    ("tabs of 4", ".. include:: tabs.rst\n   :tab-width: 4\n", r#"literal(".. unknown::\tthing\n\n\t中 body") paragraph("A :math:`x  y` end.")"#),
    ("tabs of none", ".. include:: tabs.rst\n   :tab-width: 0\n", r#"paragraph("中 body") paragraph("A :math:`xy` end.")"#),
    // A separator of lines there: its tabs are shown as the blanks they are read as.
    ("tabs after a line separator", ".. include:: separated.rst\n", r#"dlist(term("One") def("two.")) literal(".. unknown::    thing")"#),
    (
        "tabs of 4 read by the parser named",
        ".. include:: tabs.rst\n   :parser: rst\n   :tab-width: 4\n",
        r#"literal(".. unknown::\tthing\n\n\t中 body") paragraph("A :math:`x  y` end.")"#,
    ),
    ("form feeds", ".. include:: feeds.rst\n", r#"paragraph("One.") literal(".. unknown:: a\u{b}b") paragraph("End.")"#),
    (
        "in a cell",
        "=  ==\nz  .. include:: undrawn.rst\n=  ==\n\nb\n",
        r#"table(row(cell(paragraph("z")) cell(paragraph("Before.") literal(".. unknown:: thing\n\n   body") literal(":field: said") dlist(term[f](code(".. function:: f(x)")) def("Does.")) paragraph("A :math:`x+y` end.")))) paragraph("b")"#,
    ),
    (
        "in a cell of an included table",
        "a\n\n.. include:: celled.rst\n\nb\n",
        r#"paragraph("a") table(row(cell(paragraph("Part " emphasis("one") ".") unordered(listItem("item"))) cell(paragraph("z")))) paragraph("b")"#,
    ),
    // The directive as text, not read.
    ("shown", "::\n\n  .. include:: part.rst\n", r#"listing(".. include:: part.rst")"#),
    ("shown deeper than the rest", "::\n\n    .. include:: part.rst\n  b\n", r#"listing("  .. include:: part.rst\nb")"#),
];

fn including(source: &str) -> Result<acdc_parser::ParseResult, Box<dyn std::error::Error>> {
    let read = |path: &str| Ok(if path == "doc/main.rst" { Some(source.to_owned()) } else { file(path) });
    Ok(acdc_rst::parse_with_reach(source, Some(std::path::Path::new("doc/main.rst")), Some(&read))?.0)
}

#[test]
fn an_include_is_drawn_where_it_is_written() -> TestResult {
    let mut wrong = Vec::new();
    for (kind, source, expected) in INCLUDES {
        let drawn = page_outline(&serde_json::to_value(including(source)?.document())?);
        if drawn != *expected {
            wrong.push(format!("{kind}\n  expected {expected}\n  drawn    {drawn}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {} rows\n{}", wrong.len(), INCLUDES.len(), wrong.join("\n"));
    Ok(())
}

/// Every directive a document can use here, by the reader's own list.
fn directives() -> Vec<rstx::catalog::DirectiveInfo> {
    let mut options = rstx::ParseOptions::default();
    options.dialect = rstx::Dialect::SphinxSubset;
    rstx::catalog::directives(&options, &rstx::Host::default())
}

/// What a construct shows: what docutils, or Sphinx for its own markup, draws of it, or its source
/// where this crate does not draw it.
#[derive(Clone, Copy)]
enum Draws {
    /// These words and pictures.
    Words(&'static str),
    /// All of its source, for this reason.
    Source(&'static str),
    /// Nothing, for this reason.
    Nothing(&'static str),
}
use Draws::{Nothing, Source, Words};

const NOT_DRAWN: &str = "step 1 draws it later: shown as it is written";
const OUT_OF_SCOPE: &str = "`UNKNOWN` names it: out of scope";
const REFUSED: &str = "docutils refuses it, its message quotes the source";
const CONDITION: &str = "`KINDS`, section in a directive: its line as it is written, over its body";
const SIGNATURE: &str = "`KINDS`, object description: the directive as it is written, over its body";

/// Directives, what is written after the `::` of each, and what is drawn of it.
const DIRECTIVES: &[(&[&str], &str, Draws)] = &[
    (&["attention", "caution", "danger", "error", "hint", "important", "note", "seealso", "tip", "warning"], " bo", Words("bo")),
    (&["admonition", "sidebar"], " Ti\n\n   bo", Source(NOT_DRAWN)),
    (&["topic"], " Ti\n\n   bo", Source(OUT_OF_SCOPE)),
    (&["rubric"], " Ti", Words("Ti")),
    (&["centered"], " Ti", Source(OUT_OF_SCOPE)),
    (&["header"], " bo", Source(OUT_OF_SCOPE)),
    (&["footer"], " bo", Source(NOT_DRAWN)),
    // Docutils' `class`, which in Sphinx's markup is Python's.
    (&["cssclass", "rst-class"], " big", Source(NOT_DRAWN)),
    (&["cssclass", "rst-class"], " big\n\n   bo", Source(NOT_DRAWN)),
    (&["code", "code-block", "sourcecode"], " python\n\n   bo", Words("bo")),
    (&["code-block", "sourcecode"], " python\n   :caption: Ca\n\n   bo", Words("Cabo")),
    (&["parsed-literal", "epigraph", "highlights", "pull-quote"], "\n\n   bo", Words("bo")),
    (&["compound", "container"], "\n\n   bo", Source(NOT_DRAWN)),
    (&["math"], "\n\n   bo", Source(OUT_OF_SCOPE)),
    (&["line-block"], "\n\n   bo\n   be", Source("a line block, which `UNKNOWN` names written with `|`")),
    (&["acks", "hlist"], "\n\n   * bo", Source(NOT_DRAWN)),
    (&["raw"], " html\n\n   <b>bo</b>", Source(OUT_OF_SCOPE)),
    (&["image"], " i.png", Words("i.png")),
    (&["image"], " i.png\n   :alt: Al", Words("Ali.png")),
    (&["figure"], " i.png", Source(NOT_DRAWN)),
    (&["figure"], " i.png\n   :alt: Al", Source(NOT_DRAWN)),
    (&["figure"], " i.png\n\n   Ca", Source(NOT_DRAWN)),
    (&["figure"], " i.png\n\n   Ca\n\n   Le", Source(NOT_DRAWN)),
    (&["table"], " Ca\n\n   ==  ==\n   c1  c2\n   ==  ==", Words("Cac1c2")),
    (&["csv-table"], " Ca\n\n   c1,c2", Words("Cac1c2")),
    (&["list-table"], " Ca\n\n   * - c1\n     - c2", Words("Cac1c2")),
    (&["contents"], " Ti", Source(OUT_OF_SCOPE)),
    (&["include"], " part.rst", Words("Partone.item")),
    (&["literalinclude"], " code.py", Source(NOT_DRAWN)),
    (&["toctree"], "\n\n   ch", Source(OUT_OF_SCOPE)),
    (&["glossary"], "\n\n   te\n      bo", Source(OUT_OF_SCOPE)),
    (&["productionlist"], "\n   te: bo", Source(NOT_DRAWN)),
    (&["only"], " html\n\n   bo", Source(CONDITION)),
    (&["versionadded", "version-added"], " 1 bo", Words("Addedinversion1:bo")),
    (&["versionchanged", "version-changed"], " 1 bo", Words("Changedinversion1:bo")),
    (&["deprecated", "version-deprecated"], " 1 bo", Words("Deprecatedsinceversion1:bo")),
    (&["versionremoved", "version-removed"], " 1 bo", Words("Removedinversion1:bo")),
    // In a substitution definition only.
    (&["date"], "", Source(REFUSED)),
    (&["replace"], " bo", Source(REFUSED)),
    (&["unicode"], " 0x41", Source(REFUSED)),
    (&["default-role"], " emphasis", Source(NOT_DRAWN)),
    (&["role"], " red", Source(OUT_OF_SCOPE)),
    (&["title"], " Ti", Source(NOT_DRAWN)),
    (&["meta"], "\n   :k: v", Source(NOT_DRAWN)),
    (&["sectnum", "section-numbering"], "", Source(NOT_DRAWN)),
    (&["target-notes"], "", Source("`EDGES` has it drawn as it is written, beside the notes it makes")),
    (&["restructuredtext-test-directive"], "", Source(NOT_DRAWN)),
    (&["index"], " bo", Source(OUT_OF_SCOPE)),
    (&["highlight"], " c", Source(OUT_OF_SCOPE)),
    (&["tabularcolumns"], " |l|", Source(NOT_DRAWN)),
    (&["program"], " p", Source(NOT_DRAWN)),
    (&["codeauthor", "moduleauthor", "sectionauthor"], " Me", Source(NOT_DRAWN)),
    (&["module", "py:module"], " m", Source(OUT_OF_SCOPE)),
    (&["js:module", "currentmodule", "py:currentmodule"], " m", Source(NOT_DRAWN)),
    (&["c:namespace", "c:namespace-push", "cpp:namespace", "cpp:namespace-push"], " m", Source(NOT_DRAWN)),
    (&["c:namespace-pop", "cpp:namespace-pop"], "", Source(NOT_DRAWN)),
    (&["describe", "object", "option", "cmdoption", "envvar", "confval"], " -x\n\n   bo", Source(SIGNATURE)),
    (
        &[
            "function", "py:function", "method", "py:method", "js:function", "js:method", "class", "py:class", "js:class", "classmethod", "py:classmethod",
            "staticmethod", "py:staticmethod",
        ],
        " f(x)\n\n   bo",
        Source(SIGNATURE),
    ),
    (
        &[
            "attribute", "py:attribute", "data", "py:data", "js:attribute", "js:data", "decorator", "py:decorator", "decoratormethod", "py:decoratormethod",
            "exception", "py:exception", "property", "py:property", "type", "py:type",
        ],
        " f\n\n   bo",
        Source(SIGNATURE),
    ),
    (&["c:function", "c:member", "c:var", "cpp:function", "cpp:member", "cpp:var"], " int f\n\n   bo", Source(SIGNATURE)),
    (
        &[
            "c:macro", "c:struct", "cpp:struct", "c:union", "cpp:union", "c:enum", "cpp:enum", "cpp:enum-class", "cpp:enum-struct", "c:enumerator",
            "cpp:enumerator", "c:type", "cpp:type", "cpp:class",
        ],
        " f\n\n   bo",
        Source(SIGNATURE),
    ),
    (&["cpp:concept"], " template<typename T> f\n\n   bo", Source(SIGNATURE)),
    (&["rst:directive", "rst:directive:option", "rst:role"], " f\n\n   bo", Source(SIGNATURE)),
    // rstx's own, of no document.
    (&["rstx-docstring"], "\n\n   bo", Source(NOT_DRAWN)),
];

/// The other forms of a block in docutils' reference (docs/ref/rst/restructuredtext.rst).
const FORMS: &[(&str, &str, Draws)] = &[
    ("paragraph", "bo", Words("bo")),
    ("section", "Ti\n--\n\nbo", Words("Tibo")),
    ("transition", "----", Source(OUT_OF_SCOPE)),
    ("bullet list", "* bo\n\n  - be", Words("bobe")),
    ("enumerated list", "1. bo\n2. be", Words("bobe")),
    ("definition list", "te : ki\n   bo", Words("te:kibo")),
    ("field list", ":fi: bo", Source(OUT_OF_SCOPE)),
    ("option list", "-a  bo", Source(OUT_OF_SCOPE)),
    ("literal block", "::\n\n   bo", Words("bo")),
    ("quoted literal block", "::\n\n> bo", Words(">bo")),
    ("line block", "| bo\n|   be", Source(OUT_OF_SCOPE)),
    ("block quote", "   bo\n\n   -- Me", Words("boMe")),
    ("doctest block", ">>> bo\nbe", Source(OUT_OF_SCOPE)),
    ("grid table", "+----+----+\n| c1 | c2 |\n+----+----+", Words("c1c2")),
    ("simple table", "==  ==\nc1  c2\n==  ==", Words("c1c2")),
    ("malformed table", "==  ==\nc1  c2\n==  =", Source(REFUSED)),
    ("footnote", ".. [1] bo", Words("[1]bo")),
    ("citation", ".. [CIT] bo", Source(OUT_OF_SCOPE)),
    ("target", ".. _bo: http://q.r", Nothing("an address")),
    ("internal target", ".. _bo:", Nothing("a name")),
    ("anonymous target", "__ http://q.r", Nothing("an address")),
    ("substitution definition", ".. |bo| replace:: be", Nothing("text for the references to it")),
    ("comment", ".. bo be", Nothing("a comment")),
    ("empty comment", "..", Nothing("a comment")),
    ("unknown directive", ".. nosuch:: bo\n\n   be", Source(REFUSED)),
    ("unknown directive without content", ".. nosuch::", Source(REFUSED)),
    ("directive without its argument", ".. image::", Source(REFUSED)),
    ("directive with an unknown option", ".. image:: i.png\n   :bad: 1", Source(REFUSED)),
    ("directive without its content", ".. note::", Source(REFUSED)),
];

/// What a block that holds blocks shows of its own.
#[derive(Clone, Copy)]
enum Holds {
    /// These words, before what it holds.
    Own(&'static str),
    /// Its first line as it is written, before what it holds, for this reason.
    Head(&'static str),
    /// All of it as it is written, what it holds too, for this reason.
    All(&'static str),
}
use Holds::{All, Head, Own};

/// Blocks that hold blocks: what is before the content, its indentation, and what they show.
const HOLDING: &[(&str, &str, usize, Holds)] = &[
    ("container", ".. container:: k\n\n   ", 3, All(NOT_DRAWN)),
    ("compound", ".. compound::\n\n   ", 3, All(NOT_DRAWN)),
    ("admonition", ".. admonition:: Ti\n\n   ", 3, All(NOT_DRAWN)),
    ("topic", ".. topic:: Ti\n\n   ", 3, All(OUT_OF_SCOPE)),
    ("sidebar", ".. sidebar:: Ti\n\n   ", 3, All(NOT_DRAWN)),
    ("class", ".. rst-class:: k\n\n   ", 3, Head(NOT_DRAWN)),
    ("only", ".. only:: html\n\n   ", 3, Head(CONDITION)),
    ("note", ".. note::\n\n   ", 3, Own("")),
    ("item", "* ", 2, Own("")),
    ("quote", "   ", 3, Own("")),
    ("field", ":fi: bo\n\n     ", 5, All(OUT_OF_SCOPE)),
    ("definition", "te\n   ", 3, Own("te")),
    ("figure's legend", ".. figure:: f.png\n\n   Ca\n\n   ", 3, All(NOT_DRAWN)),
];

const IN_THEM: &[&str] = &["image", "figure", "raw", "toctree", "math", "line-block", "csv-table", "topic", "sidebar"];

/// Blocks docutils does not take in these holders: "may not be used within topics or body
/// elements", "within a sidebar element".
const NOT_IN: &[(&str, &[&str])] = &[
    ("topic", &["container", "compound", "admonition", "topic", "note", "item", "quote", "field", "definition"]),
    ("sidebar", &["container", "compound", "admonition", "topic", "sidebar", "note", "item", "quote", "field", "definition"]),
];

/// The words and pictures of a page in the order it draws them, blanks left out.
fn visible(node: &Value, out: &mut String) {
    if let Some(text) = is_text(node) {
        out.extend(text.chars().filter(|c| !c.is_whitespace()));
        return;
    }
    match node {
        Value::Array(nodes) => nodes.iter().for_each(|node| visible(node, out)),
        Value::Object(fields) => {
            const FIRST: &[&str] = &["title", "terms", "principal"];
            FIRST.iter().filter_map(|&field| fields.get(field)).for_each(|node| visible(node, out));
            fields.iter().filter(|(field, _)| !FIRST.contains(&field.as_str())).for_each(|(_, node)| visible(node, out));
            if word(node, "name") == "image" {
                out.push_str(node.get("source").map_or_default(|source| word(source, "value")));
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// What the page shows of `part`, written in it, in a file it includes, or in one that file does.
fn shown_by(part: &str) -> Result<[String; 3], Box<dyn std::error::Error>> {
    let part = format!("{part}\n");
    let pages = [(part.as_str(), ""), (".. include:: one.rst\n", part.as_str()), (".. include:: one.rst\n", "zq\n\n.. include:: two.rst\n\nzq\n")];
    let mut out = [const { String::new() }; 3];
    for ((main, one), out) in pages.into_iter().zip(&mut out) {
        let main = format!("zq\n\n{main}\nzq\n\nSe\n==\n\nzq\n");
        let read = |path: &str| {
            Ok(match path {
                "doc/main.rst" => Some(main.clone()),
                "doc/one.rst" => Some(one.to_owned()),
                "doc/two.rst" => Some(part.clone()),
                _ => file(path),
            })
        };
        let parsed = acdc_rst::parse_with_reach(&main, Some(std::path::Path::new("doc/main.rst")), Some(&read))?.0;
        let mut words = String::new();
        visible(&serde_json::to_value(parsed.document())?, &mut words);
        let around = words.strip_prefix("zq").and_then(|words| words.strip_suffix("zqSezq"));
        *out = around.map_or_else(|| format!("(page) {words}"), str::to_owned);
    }
    let [direct, included, deep] = out;
    // A `header` or a `footer` stands before all of its file.
    let around = deep.strip_prefix("zq").and_then(|words| words.strip_suffix("zq")).or_else(|| deep.strip_suffix("zqzq"));
    let deep = around.map_or_else(|| format!("(file) {deep}"), str::to_owned);
    Ok([direct, included, deep])
}

/// A block shows one thing, wherever it is written.
#[test]
fn what_is_shown_is_shown_from_an_included_file_too() -> TestResult {
    let written = |name: &str, rest: &str| format!(".. {name}::{rest}");
    let bare = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let answer = |draws: Draws, source: &str| match draws {
        Words(words) => (words.to_owned(), ""),
        Source(why) => (bare(source), why),
        Nothing(why) => (String::new(), why),
    };
    // A row: its name, its source, the one text it shows and why.
    let mut rows: Vec<(String, String, String, &str)> = Vec::new();
    for &(names, rest, draws) in DIRECTIVES {
        for name in names {
            let source = written(name, rest);
            let (shown, why) = answer(draws, &source);
            rows.push((format!("{name}{rest:?}"), source, shown, why));
        }
    }
    for &(name, source, draws) in FORMS {
        let (shown, why) = answer(draws, source);
        rows.push((name.to_owned(), source.to_owned(), shown, why));
    }
    for &(holder, open, indent, holds) in HOLDING {
        for name in IN_THEM {
            let refused = NOT_IN.iter().any(|(block, holders)| block == name && holders.contains(&holder));
            for &(_, rest, draws) in DIRECTIVES.iter().filter(|(names, ..)| names.contains(name)) {
                let body = written(name, rest).replace("\n   ", &format!("\n{}", " ".repeat(indent + 3)));
                let (inner, why) = answer(if refused { Source(REFUSED) } else { draws }, &body);
                let (shown, why) = match holds {
                    Own(own) => (format!("{own}{inner}"), why),
                    Head(head) => (format!("{}{inner}", bare(open)), if why.is_empty() { head } else { why }),
                    All(all) => (format!("{}{}", bare(open), bare(&body)), all),
                };
                rows.push((format!("{name}{rest:?} in {holder}"), format!("{open}{body}"), shown, why));
            }
        }
    }
    let covered: BTreeSet<&str> = DIRECTIVES.iter().flat_map(|(names, ..)| names.iter().copied()).collect();
    let known: Vec<String> = directives().into_iter().map(|info| info.name).collect();
    assert_eq!(known.iter().filter(|name| !covered.contains(name.as_str())).collect::<Vec<_>>(), Vec::<&String>::new(), "no row");
    assert_eq!(covered.iter().filter(|name| !known.iter().any(|known| known == *name)).collect::<Vec<_>>(), Vec::<&&str>::new(), "not known");
    let (mut wrong, count) = (Vec::new(), rows.len());
    for (name, source, expected, why) in rows {
        for (place, text) in ["written directly", "in an included file", "in a file that one includes"].iter().zip(shown_by(&source)?) {
            if text != expected {
                wrong.push(format!("{name}, {place}\n  expected {expected:?} {why}\n  shown    {text:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong in {count} rows\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

/// Whatever an include brings in stands on its directive in the main file, and every other text on
/// its own letters there.
#[test]
fn included_text_stands_on_its_directive() -> TestResult {
    let mut wrong = Vec::new();
    let (mut included, mut in_files) = (0, 0);
    for (kind, source, _) in INCLUDES {
        let parsed = including(source)?;
        let directives: Vec<u32> = source.lines().zip(1..).filter(|(line, _)| line.contains(".. include::")).map(|(_, n)| n).collect();
        let positions = SourcePositions::new(source);
        for inline in parsed.document().content_occurrences().flat_map(|field| field.content().inlines()) {
            let at = inline.location();
            if [at.absolute_start(), at.absolute_end()].iter().any(|&byte| byte >= source.len() || !source.is_char_boundary(byte)) {
                wrong.push(format!("{kind}: {}..{} is no place of the main file", at.absolute_start(), at.absolute_end()));
            }
            // What stands in a file stands where that file holds it: the first word of a text.
            if let (Some(chain), InlineKind::Verbatim(text)) = (at.start().include_chain(), inline.kind())
                && let Some(word) = text.text().split_whitespace().next()
            {
                let name = chain.last().unwrap_or_default();
                let held = FILES.iter().find(|(path, _)| path.ends_with(name.trim_start_matches("../")));
                let line = held.and_then(|(_, text)| text.trim_start_matches('\u{feff}').lines().nth(usize::try_from(at.start().line()).ok()? - 1)).unwrap_or_default();
                let from: String = line.chars().skip(usize::try_from(at.start().column())? - 1).collect();
                if !from.trim_start().starts_with(word) {
                    wrong.push(format!("{kind}: {word:?} of {name} at line {} column {}, where {from:?} is", at.start().line(), at.start().column()));
                }
                in_files += 1;
            }
            if at.start().include_line() != at.end().include_line() {
                wrong.push(format!("{kind}: a text from {:?} to {:?}", at.start(), at.end()));
            }
            for place in [at.start(), at.end()] {
                match place.include_line() {
                    Some(line) if directives.contains(&line) && place.include_chain().is_some() => included += 1,
                    None if place.include_chain().is_none() => {
                        let byte = positions.byte(usize::try_from(place.line())?, usize::try_from(place.column())?);
                        if byte.is_none() {
                            wrong.push(format!("{kind}: line {} column {} is not in the main file", place.line(), place.column()));
                        }
                    }
                    line => wrong.push(format!("{kind}: include line {line:?}")),
                }
            }
        }
        let page = serde_json::to_value(parsed.document())?;
        // The page tells a block's title from its text by where each starts.
        for block in page.get("blocks").and_then(Value::as_array).into_iter().flatten() {
            let start = |field: &str| block.pointer(&format!("/{field}/0/location/0")).cloned().unwrap_or_default();
            if start("title").is_object() && start("title").get("file").is_none() && start("title") == start("inlines") {
                wrong.push(format!("{kind}: a title and its text both start at {}", start("title")));
            }
        }
        let mut found = Vec::new();
        texts(&page, &mut found);
        for word in ["a", "b", ".. include:: gone.rst", ".. include:: main.rst", ".. include:: part.rst"] {
            let own = found.iter().find(|(text, _)| *text == word).filter(|_| source.contains(&format!("\n{word}\n")) || source.starts_with(&format!("{word}\n")));
            if let Some((_, [start, end])) = own
                && positions.span(*start, *end).and_then(|at| source.get(at)) != Some(word)
                && kind != &"table"
            {
                wrong.push(format!("{kind}: {word:?} stands at {start:?} to {end:?}"));
            }
        }
        let told: Vec<(usize, &str)> = parsed.include_directives().iter().map(|directive| (directive.line, directive.target.as_str())).collect();
        let written: Vec<(usize, &str)> = source.lines().zip(1..).filter(|_| !kind.starts_with("shown")).filter_map(|(line, n)| Some((n, line.split_once(".. include:: ")?.1))).collect();
        if told != written {
            wrong.push(format!("{kind}: directives {told:?}, written {written:?}"));
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    assert!(included > 60 && in_files > 10, "fixture control: {included} places, {in_files} texts");
    Ok(())
}

/// Only `include` reads files, and it asks for each by its path from the main file's.
#[test]
fn every_file_an_include_needs_is_asked_for() {
    let rows: &[(&str, &[&str])] = &[
        (".. include:: long.rst\n", &["doc/long.rst", "doc/sub/deep.rst", "doc/lines.txt"]),
        (".. Include:: ../up.rst\n\n.. include:: /abs/x.rst\n\n.. include:: <isonum.txt>\n", &["up.rst", "/abs/x.rst"]),
        (".. csv-table::\n   :file: a.csv\n\n.. raw:: html\n   :file: a.html\n\n.. literalinclude:: a.py\n", &[]),
        ("none\n", &[]),
    ];
    for (source, expected) in rows {
        // A file is read once it was asked for: the page is made when no other is needed.
        let known = std::cell::RefCell::new(Vec::new());
        let read = |path: &str| {
            let new = !known.borrow().iter().any(|name| name == path);
            if new {
                known.borrow_mut().push(path.to_owned());
                return Err(acdc_rst::NotRead);
            }
            Ok(file(path))
        };
        let parse = || acdc_rst::parse_with_reach(source, Some(std::path::Path::new("doc/main.rst")), Some(&read));
        loop {
            let before = known.borrow().len();
            let parsed = parse();
            if known.borrow().len() == before {
                assert!(parsed.is_ok(), "{source}");
                break;
            }
            assert!(matches!(parsed, Err(acdc_rst::Error::NotRead(_))), "{source}: made without {:?}", known.borrow());
        }
        let mut asked = known.take();
        asked.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(asked, expected, "{source}");
    }
}

fn file(path: &str) -> Option<String> {
    FILES.iter().find(|(name, _)| *name == path).map(|(_, text)| (*text).to_owned())
}

#[test]
fn half_written_text_never_fails() {
    let nested = |line: fn(usize) -> String| (0..200).map(line).collect::<String>();
    let deep = [nested(|_| "* ".to_owned()) + "x\n", nested(|n| format!("{}x\n\n", " ".repeat(n))), nested(|n| format!("{}.. note:: x\n\n", "   ".repeat(n)))];
    for source in deep {
        // A wasm module has 1 MB; the frames of an unoptimized build are about three times as large.
        let read = std::thread::Builder::new().stack_size(2 << 20).spawn(move || acdc_rst::parse(&source, None).is_ok());
        assert!(read.is_ok_and(|thread| thread.join().is_ok_and(|read| read)));
    }
    let mut cuts = 0;
    let mut wrong = Vec::new();
    for source in samples() {
        for (at, _) in source.char_indices().chain([(source.len(), ' ')]) {
            let half = source.get(..at).unwrap_or_default();
            cuts += 1;
            match std::panic::catch_unwind(|| page(half).map(|page| page_outline(&page)).map_err(|e| e.to_string())) {
                Ok(Ok(drawn)) if drawn.is_empty() && half.contains(|c: char| c.is_alphanumeric()) && !half.contains("..") => wrong.push(format!("{half:?}: an empty page")),
                Ok(Ok(_)) => {}
                Ok(Err(error)) => wrong.push(format!("{half:?}: {error}")),
                Err(_) => wrong.push(format!("{half:?}: panicked")),
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cuts} cuts\n{}", wrong.len(), wrong.join("\n"));
}
