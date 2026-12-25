// tests.rs holds listed.

use super::*;

/// Each symbol as `kind qualified first-last`.
fn listed(lang: Lang, source: &str) -> Vec<String> {
    outline(lang, source.as_bytes())
        .symbols
        .iter()
        .map(|s| {
            format!(
                "{} {} {}-{}",
                s.kind.label(),
                s.qualified,
                s.start_line,
                s.end_line
            )
        })
        .collect()
}

fn symbol(lang: Lang, source: &str, qualified: &str) -> Symbol {
    outline(lang, source.as_bytes())
        .symbols
        .into_iter()
        .find(|s| s.qualified == qualified)
        .unwrap_or_else(|| panic!("no symbol {qualified}"))
}

const RUST: &str = r#"/// A point.
#[derive(Debug)]
pub struct Point {
    pub x: i32,
}

pub enum Shape {
    Circle(f32),
}

pub trait Area {
    fn area(&self) -> f32;
}

impl Area for Shape {
    /// Computes it.
    fn area(&self) -> f32 {
        fn helper(x: f32) -> f32 {
            x * 2.0
        }
        let fake = "fn not_a_function() {}";
        helper(1.0)
    }
}

pub const MAX: usize = 10;
pub type Alias = Vec<Point>;

mod inner {
    pub fn deep() {}
}

extern "C" {
    fn c_function(x: i32) -> i32;
}
"#;

#[test]
fn rust_lists_items_with_their_containers() {
    assert_eq!(
        listed(Lang::Rust, RUST),
        [
            "struct Point 3-5",
            "field Point::x 4-4",
            "enum Shape 7-9",
            "variant Shape::Circle 8-8",
            "trait Area 11-13",
            "method Area::area 12-12",
            "impl Shape 15-24",
            "method Shape::area 17-23",
            "fn Shape::area::helper 18-20",
            "const MAX 26-26",
            "type Alias 27-27",
            "mod inner 29-31",
            "fn inner::deep 30-30",
            "fn c_function 34-34",
        ]
    );
}

#[test]
fn rust_doc_comment_and_attributes_start_the_symbol() {
    let point = symbol(Lang::Rust, RUST, "Point");
    assert_eq!((point.doc_line, point.start_line), (1, 3));
    let area = symbol(Lang::Rust, RUST, "Shape::area");
    assert_eq!(area.doc_line, 16);
    assert_eq!(area.signature, "fn area(&self) -> f32");
    assert!(area.has_body);
    // The signature in the trait has no body.
    assert!(!symbol(Lang::Rust, RUST, "Area::area").has_body);
    // The enum and its impl block share one qualified name.
    let block = outline(Lang::Rust, RUST.as_bytes())
        .symbols
        .into_iter()
        .find(|s| s.kind == SymbolKind::Impl)
        .expect("an impl block");
    assert_eq!(
        (block.qualified.as_str(), block.signature.as_str()),
        ("Shape", "impl Area for Shape")
    );
}

#[test]
fn enclosing_symbol_is_the_innermost_one() {
    let outline = outline(Lang::Rust, RUST.as_bytes());
    let name = |line| outline.enclosing(line).map(|s| s.qualified.clone());
    assert_eq!(name(19).as_deref(), Some("Shape::area::helper"));
    assert_eq!(name(22).as_deref(), Some("Shape::area"));
    assert_eq!(name(15).as_deref(), Some("Shape"));
    // A line between items belongs to none. A field never counts as the holder.
    assert_eq!(name(25), None);
    assert_eq!(name(4).as_deref(), Some("Point"));
}

const GO: &str = "package main

// Server serves.
type Server struct {
\tAddr, Host string
}

type Handler interface {
\tServe(req string) error
}

type (
\tID int
)

const Version = \"1.0\"

var x, y int

// Start starts.
func (s *Server) Start(ctx string) error {
\traw := `func fake() {}`
\treturn nil
}

func main() {}
";

#[test]
fn go_names_a_method_after_its_receiver() {
    assert_eq!(
        listed(Lang::Go, GO),
        [
            "struct Server 4-6",
            "field Server.Addr 5-5",
            "field Server.Host 5-5",
            "interface Handler 8-10",
            "method Handler.Serve 9-9",
            "type ID 13-13",
            "const Version 16-16",
            "var x 18-18",
            "var y 18-18",
            "method Server.Start 21-24",
            "fn main 26-26",
        ]
    );
    assert_eq!(
        symbol(Lang::Go, GO, "Server").signature,
        "type Server struct"
    );
    assert_eq!(symbol(Lang::Go, GO, "Server.Start").doc_line, 20);
}

const PYTHON: &str = r#""""Module docstring.

def fake():
    pass
"""
MAX_SIZE = 10

@decorator
def top(
    a: int,
) -> int:
    def nested():
        return 1
    local = 5
    return nested()


class Base:
    count = 0

    def method(self):
        return 1

if TYPE_CHECKING:
    def only_typing(): ...

async def tail():
    pass
"#;

#[test]
fn python_starts_at_the_decorator_and_ignores_a_docstring() {
    assert_eq!(
        listed(Lang::Python, PYTHON),
        [
            "const MAX_SIZE 6-6",
            "fn top 8-15",
            "fn top.nested 12-13",
            "class Base 18-22",
            "field Base.count 19-19",
            "method Base.method 21-22",
            "fn only_typing 25-25",
            "fn tail 27-28",
        ]
    );
    assert_eq!(
        symbol(Lang::Python, PYTHON, "top").signature,
        "def top( a: int, ) -> int"
    );
}

const TSX: &str = r#"export interface Props {
  title: string;
  render(): void;
}

export type Mode = "a" | "b";

export enum Color {
  Red,
}

export function App({ title }: Props): JSX.Element {
  const handleClick = () => {
    return 1;
  };
  const value = 5;
  return <button onClick={handleClick}>it's {title}</button>;
}

export const Arrow = async (x: number): Promise<number> => x * 2;

export default class Widget {
  private n = 0;
  static create = () => new Widget();
  async load<T>(url: string): Promise<T> {
    const re = /\{[^}]*\}/g;
    return fetch(`${url}/${re.source}`) as any;
  }
}

namespace NS {
  export function inNs() {}
}

export const api = {
  get() { return 1; },
  plain: 3,
};
"#;

#[test]
fn tsx_reads_exports_arrows_classes_and_namespaces() {
    assert_eq!(
        listed(Lang::Tsx, TSX),
        [
            "interface Props 1-4",
            "field Props.title 2-2",
            "method Props.render 3-3",
            "type Mode 6-6",
            "enum Color 8-10",
            "variant Color.Red 9-9",
            "fn App 12-18",
            "fn App.handleClick 13-15",
            "fn Arrow 20-20",
            "class Widget 22-29",
            "field Widget.n 23-23",
            "method Widget.create 24-24",
            "method Widget.load 25-28",
            "mod NS 31-33",
            "fn NS.inNs 32-32",
            "const api 35-38",
            "method api.get 36-36",
        ]
    );
}

const CPP: &str = r#"#define MAX_N 10
namespace outer::inner {

// A widget.
template <typename T>
class Widget : public Base {
 public:
  Widget(int n) : n_(n) {}
  ~Widget();
  void draw() const noexcept override;
  bool operator==(const Widget& o) const { return n_ == o.n_; }
  enum class Mode { A, B };
 private:
  int n_;
};

template <typename T>
void Widget<T>::draw() const noexcept {
  /* } */ char c = '}';
  auto s = R"x(void fake() { })x";
}

int free_fn(int a);
using Alias = int;
typedef struct { int x; } Point;

namespace {
void hidden() {}
}

}  // namespace outer::inner

extern "C" {
int c_api(void);
}

TEST(Suite, Case) {
  EXPECT_EQ(1, 1);
}

class API_EXPORT Exported { void m(); };
"#;

#[test]
fn cpp_reads_templates_out_of_line_methods_and_macro_made_items() {
    assert_eq!(
        listed(Lang::Cpp, CPP),
        [
            "macro MAX_N 1-1",
            "mod outer::inner 2-31",
            "class outer::inner::Widget 5-15",
            "method outer::inner::Widget::Widget 8-8",
            "method outer::inner::Widget::~Widget 9-9",
            "method outer::inner::Widget::draw 10-10",
            "method outer::inner::Widget::operator== 11-11",
            "enum outer::inner::Widget::Mode 12-12",
            "variant outer::inner::Widget::Mode::A 12-12",
            "variant outer::inner::Widget::Mode::B 12-12",
            "field outer::inner::Widget::n_ 14-14",
            "method outer::inner::Widget::draw 17-21",
            "fn outer::inner::free_fn 23-23",
            "type outer::inner::Alias 24-24",
            "struct outer::inner::Point 25-25",
            "field outer::inner::Point::x 25-25",
            "fn outer::inner::hidden 28-28",
            "fn c_api 34-34",
            "fn TEST(Suite, Case) 37-39",
            "class Exported 41-41",
            "method Exported::m 41-41",
        ]
    );
    // The comment above the template belongs to the class.
    assert_eq!(symbol(Lang::Cpp, CPP, "outer::inner::Widget").doc_line, 4);
}

#[test]
fn cpp_keeps_the_declarations_around_an_unbalanced_conditional() {
    let source = "#ifdef FOO\nvoid a() {\n#else\nvoid a(int x) {\n#endif\n}\n\nstruct After { int v; };\nenum Color { RED };\n";
    let names: Vec<String> = outline(Lang::Cpp, source.as_bytes())
        .symbols
        .iter()
        .map(|s| s.qualified.clone())
        .collect();
    for expected in ["a", "After", "Color", "Color::RED"] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} missing from {names:?}"
        );
    }
}

#[test]
fn c_typedef_names_an_anonymous_type() {
    let source = "typedef enum { ONE, TWO } num_t;\nstatic int add(int a, int b) { return a + b; }\nint *make(void);\n";
    assert_eq!(
        listed(Lang::C, source),
        [
            "enum num_t 1-1",
            "variant num_t::ONE 1-1",
            "variant num_t::TWO 1-1",
            "fn add 2-2",
            "fn make 3-3",
        ]
    );
}

#[test]
fn java_and_csharp_nest_members_under_their_types() {
    let java = "package p;\n\npublic class Order {\n    private int n;\n    public Order(int n) { this.n = n; }\n    public void run() {}\n    enum Status { OPEN }\n}\n";
    assert_eq!(
        listed(Lang::Java, java),
        [
            "class Order 3-8",
            "field Order.n 4-4",
            "method Order.Order 5-5",
            "method Order.run 6-6",
            "enum Order.Status 7-7",
            "variant Order.Status.OPEN 7-7",
        ]
    );
    let csharp = "namespace App.Core\n{\n    public class Service\n    {\n        public string Name { get; set; }\n        public int Run(string arg)\n        {\n            return 1;\n        }\n    }\n}\n";
    assert_eq!(
        listed(Lang::CSharp, csharp),
        [
            "mod App.Core 1-11",
            "class App.Core.Service 3-10",
            "field App.Core.Service.Name 5-5",
            "method App.Core.Service.Run 6-9",
        ]
    );
}

#[test]
fn bash_and_ruby_list_their_functions() {
    let bash =
        "#!/usr/bin/env bash\n# Says hi.\ngreet() {\n  echo hi\n}\nfunction build {\n  make\n}\n";
    assert_eq!(listed(Lang::Bash, bash), ["fn greet 3-5", "fn build 6-8"]);
    let ruby = "module Outer\n  class Thing\n    def initialize(x)\n      @x = x\n    end\n    def self.build\n      new(1)\n    end\n  end\nend\n";
    assert_eq!(
        listed(Lang::Ruby, ruby),
        [
            "mod Outer 1-10",
            "class Outer::Thing 2-9",
            "method Outer::Thing::initialize 3-5",
            "method Outer::Thing::self.build 6-8",
        ]
    );
}

#[test]
fn markdown_headings_nest_and_skip_code_fences() {
    let source =
        "# Title\n\n## Setup\n\n```bash\n# not a heading\n```\n\n### Deep\n\n## Usage\n\nmore\n";
    assert_eq!(
        listed(Lang::Markdown, source),
        [
            "heading Title 1-13",
            "heading Title > Setup 3-10",
            "heading Title > Setup > Deep 9-10",
            "heading Title > Usage 11-13",
        ]
    );
}

#[test]
fn a_language_with_no_grammar_gets_declaration_shaped_lines() {
    let kotlin = "package foo\n\ninterface Repo {\n    fun find(id: Int): User?\n}\n\nclass RepoImpl : Repo {\n    override fun find(id: Int): User? {\n        return null\n    }\n}\n\nfun topLevel() = 1\n";
    assert_eq!(
        listed(Lang::Other, kotlin),
        [
            "interface Repo 3-5",
            "fn Repo.find 4-5",
            "class RepoImpl 7-11",
            "fn RepoImpl.find 8-11",
            "fn topLevel 13-13",
        ]
    );
}

#[test]
fn a_renamed_copy_has_the_same_print_and_a_changed_one_does_not() {
    let source = r#"
fn total(items: &[Item], rate: f64) -> f64 {
    let mut sum = 0.0;
    for item in items {
        if item.price > 10.0 {
            sum += item.price * rate;
        } else {
            sum += item.price;
        }
    }
    sum.round()
}

fn amount(rows: &[Row], factor: f64) -> f64 {
    let mut acc = 0.0;
    for row in rows {
        if row.cost > 10.0 {
            acc += row.cost * factor;
        } else {
            acc += row.cost;
        }
    }
    acc.round()
}

fn other(rows: &[Row]) -> usize {
    let mut seen = Vec::new();
    for row in rows {
        if !seen.contains(&row.id) {
            seen.push(row.id);
        }
    }
    seen.len() + rows.iter().filter(|r| r.cost > 1.0).count()
}
"#;
    let print = |name: &str| symbol(Lang::Rust, source, name).print.expect("a print");
    let (total, amount, other) = (print("total"), print("amount"), print("other"));
    assert_eq!(total.hash, amount.hash);
    assert_eq!(total.similarity(&amount), 100);
    assert_ne!(total.hash, other.hash);
    assert!(
        total.similarity(&other) < 50,
        "{}",
        total.similarity(&other)
    );
}

#[test]
fn roles_tell_code_from_comments_and_strings() {
    let source = "fn run() {\n    // call helper here\n    let s = \"helper\";\n    helper();\n}\n";
    assert_eq!(
        roles(Lang::Rust, source.as_bytes(), &[(2, 12), (3, 13), (4, 4)]),
        [Role::Comment, Role::Text, Role::Code]
    );
}

#[test]
fn a_long_signature_is_cut_and_counted_lines_ignore_a_last_newline() {
    assert_eq!(count_lines(b"a\nb\n"), 2);
    assert_eq!(count_lines(b"a\nb"), 2);
    assert_eq!(count_lines(b""), 0);
    let long = format!("fn f({}) {{}}", "a: usize, ".repeat(60));
    let signature = symbol(Lang::Rust, &long, "f").signature;
    assert!(signature.ends_with('…'));
    assert_eq!(signature.chars().count(), MAX_SIGNATURE_CHARS + 1);
}
