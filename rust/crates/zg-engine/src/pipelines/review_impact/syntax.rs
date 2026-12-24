//! Extract review candidates in one pass. The graph resolves their targets separately.

use std::path::Path;

use tree_sitter::{Node, Parser};

#[derive(Debug, Default)]
pub(super) struct Syntax {
    pub definitions: Vec<Definition>,
    pub calls: Vec<Call>,
}

#[derive(Debug)]
pub(super) struct Definition {
    pub name: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug)]
pub(super) struct Call {
    pub name: String,
    pub line: usize,
    pub column: usize,
}

fn field<'a>(node: Node<'a>, names: &[&str]) -> Option<Node<'a>> {
    names
        .iter()
        .find_map(|&name| node.child_by_field_name(name))
}

fn identifier(node: Node<'_>, source: &str) -> Option<String> {
    let span = node.byte_range();
    if span.len() > 256 {
        return None;
    }
    let name = source.get(span)?;
    let mut chars = name.chars();
    if !matches!(chars.next()?, 'a'..='z' | 'A'..='Z' | '_' | '$') {
        return None;
    }
    chars
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
        .then(|| name.to_owned())
}

fn definition_name(node: Node<'_>) -> Option<Node<'_>> {
    if let Some(name) = node.child_by_field_name("name") {
        return Some(name);
    }
    if let Some(mut decl) = node.child_by_field_name("declarator") {
        while let Some(inner) = decl.child_by_field_name("declarator") {
            decl = inner;
        }
        return Some(decl.child_by_field_name("name").unwrap_or(decl));
    }
    if matches!(node.kind(), "arrow_function" | "function_expression") {
        let parent = node.parent()?;
        if matches!(
            parent.kind(),
            "variable_declarator" | "pair" | "field_definition" | "public_field_definition"
        ) {
            return field(parent, &["name", "key", "property"]);
        }
    }
    None
}

fn call_name(node: Node<'_>) -> Option<Node<'_>> {
    let mut target = field(node, &["name", "function"])?;
    loop {
        target = match target.kind() {
            "generic_function" | "template_function" | "generic_name" => {
                field(target, &["function", "name"]).or_else(|| target.named_child(0))?
            }
            "member_expression"
            | "field_expression"
            | "member_access_expression"
            | "attribute"
            | "selector_expression"
            | "qualified_identifier"
            | "scoped_identifier"
            | "pointer_member_expression" => {
                field(target, &["field", "property", "name", "attribute"])?
            }
            _ => return Some(target),
        };
    }
}

pub(super) fn scan(path: &Path, source: &str) -> Option<Syntax> {
    let grammar = match path.extension()?.to_str()? {
        "c" => tree_sitter_c::LANGUAGE,
        "cpp" | "cc" | "h" | "hpp" | "cxx" | "hxx" | "hh" => tree_sitter_cpp::LANGUAGE,
        "go" => tree_sitter_go::LANGUAGE,
        "java" => tree_sitter_java::LANGUAGE,
        "js" | "jsx" | "cjs" | "mjs" => tree_sitter_javascript::LANGUAGE,
        "php" => tree_sitter_php::LANGUAGE_PHP,
        "py" => tree_sitter_python::LANGUAGE,
        "rs" => tree_sitter_rust::LANGUAGE,
        "ts" | "mts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX,
        _ => return None,
    };
    let mut parser = Parser::new();
    parser.set_language(&grammar.into()).ok()?;
    let tree = parser.parse(source, None)?;
    // A recovered partial tree must not count as a verified absence of calls.
    if tree.root_node().has_error() {
        return None;
    }
    let mut syntax = Syntax::default();
    let mut stack = vec![tree.root_node()];
    let mut cursor = tree.walk();
    while let Some(node) = stack.pop() {
        stack.extend(node.named_children(&mut cursor));
        match node.kind() {
            "function_definition"
            | "method_definition"
            | "method_declaration"
            | "function_declaration"
            | "function_item"
            | "arrow_function"
            | "function_expression"
            | "constructor_declaration"
            | "function_implementation"
            | "local_function_statement"
            | "generator_function_declaration" => {
                if let Some(name) = definition_name(node).and_then(|n| identifier(n, source)) {
                    syntax.definitions.push(Definition {
                        name,
                        start: node.start_position().row + 1,
                        end: node.end_position().row + 1,
                    });
                }
            }
            "call_expression"
            | "call"
            | "method_invocation"
            | "invocation_expression"
            | "function_call_expression"
            | "member_call_expression"
            | "scoped_call_expression"
            | "nullsafe_member_call_expression" => {
                if let Some(target) = call_name(node)
                    && let Some(name) = identifier(target, source)
                {
                    let point = target.start_position();
                    syntax.calls.push(Call {
                        name,
                        line: point.row + 1,
                        column: point.column + 1,
                    });
                }
            }
            _ => {}
        }
    }
    Some(syntax)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_function_and_member_byte_column() {
        let src = "const run = () => {\n  /*雪*/ api.read<string>();\n};";
        let syntax = scan(Path::new("app.ts"), src).expect("valid TypeScript");
        let def = &syntax.definitions[0];
        assert_eq!((def.name.as_str(), def.start, def.end), ("run", 1, 3));
        let call = &syntax.calls[0];
        assert_eq!(
            (call.name.as_str(), call.line, call.column),
            ("read", 2, 15)
        );
    }

    #[test]
    fn qualified_cpp_declarator_and_pointer_call() {
        let src = "bool Widget::run() { return client->save(); }";
        let syntax = scan(Path::new("widget.cpp"), src).expect("valid C++");
        assert_eq!(syntax.definitions[0].name, "run");
        assert_eq!(syntax.calls[0].name, "save");
        assert!(scan(Path::new("bad.cpp"), "void broken(").is_none());
        assert!(scan(Path::new("widget.txt"), src).is_none());
    }
}
