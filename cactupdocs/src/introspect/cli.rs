//! CLI introspection: parse `src/args.rs` (clap derive) into a [`CliModel`].

use crate::model::{CliArg, CliCommand, CliModel};
use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::path::Path;
use syn::{
    parse_file, Attribute, Expr, ExprLit, Field, Fields, GenericArgument, Lit, Meta,
    PathArguments, Type, TypePath, Variant,
};

/// Which commands lead a list, usage lines, examples, and the options shown by
/// a command: the same tables that cactup's own help is made from.
#[path = "../../../src/cli/tables.rs"]
mod tables;

/// The structs and enums of `args.rs` by name, for resolving field types.
struct Types<'a> {
    structs: HashMap<String, &'a syn::ItemStruct>,
    enums: HashMap<String, &'a syn::ItemEnum>,
}

/// Parse `<repo_root>/src/args.rs` and build the command tree.
pub fn introspect(repo_root: &Path) -> Result<CliModel> {
    let args_path = repo_root.join("src").join("args.rs");
    let source = std::fs::read_to_string(&args_path)?;
    let file = parse_file(&source)?;

    let mut types = Types { structs: HashMap::new(), enums: HashMap::new() };
    for item in &file.items {
        match item {
            syn::Item::Struct(s) => {
                types.structs.insert(s.ident.to_string(), s);
            }
            syn::Item::Enum(e) => {
                types.enums.insert(e.ident.to_string(), e);
            }
            _ => {}
        }
    }

    // Find the root command (struct with #[derive(Parser)])
    let root_struct = types
        .structs
        .values()
        .find(|s| has_derive_parser(&s.attrs))
        .ok_or_else(|| anyhow!("No struct with #[derive(Parser)] found in args.rs"))?;

    let mut root = CliCommand {
        name: "cactup".to_string(),
        path: vec!["cactup".to_string()],
        ..CliCommand::default()
    };
    root.about = clap_metas(&root_struct.attrs).iter().find_map(|m| str_value(m, "about"));
    add_fields(&mut root, &root_struct.fields, &types)?;
    group(&mut root);
    let globals = root.args.clone();
    for sub in &mut root.subcommands {
        drop_idle_options(sub, &globals);
    }

    Ok(CliModel { root })
}

/// Drop the options that the help leaves out where they do nothing, and note
/// which of `globals` it shows, at every level.
fn drop_idle_options(cmd: &mut CliCommand, globals: &[CliArg]) {
    let path = &cmd.path[1..];
    let hidden = tables::entry(tables::HIDDEN, path).unwrap_or_default();
    cmd.args.retain(|arg| !hidden.contains(&arg.name.as_str()));
    let own = tables::entry(tables::GLOBALS, path).unwrap_or_default();
    for sub in &mut cmd.subcommands {
        drop_idle_options(sub, globals);
    }
    for global in globals {
        let long = global.long.clone().unwrap_or_else(|| to_kebab_case(&global.name));
        let name = global.name.as_str();
        if tables::EVERYWHERE.contains(&name)
            || own.contains(&name)
            || cmd.subcommands.iter().any(|sub| sub.globals.contains(&long))
        {
            cmd.globals.push(long);
        }
    }
}

/// Order the subcommands as the help does, and add what it says beyond the
/// clap definitions, at every level.
fn group(cmd: &mut CliCommand) {
    if cmd.subcommands.is_empty() {
        return;
    }
    let path = &cmd.path[1..];
    let common = tables::entry(tables::COMMON, path).unwrap_or_default();
    for sub in &mut cmd.subcommands {
        sub.common = common.contains(&sub.name.as_str());
    }
    cmd.subcommands.sort_by(|a, b| (!a.common, &a.name).cmp(&(!b.common, &b.name)));
    cmd.usage = tables::usage(path);
    cmd.examples = tables::entry(tables::EXAMPLES, path)
        .unwrap_or_default()
        .iter()
        .map(|(line, what)| (line.to_string(), what.to_string()))
        .collect();
    cmd.subcommands.iter_mut().for_each(group);
}

fn has_derive_parser(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        matches!(&attr.meta, Meta::List(list) if list.path.is_ident("derive")
            && parse_clap_metas(list).iter().any(|m| is_word(m, "Parser")))
    })
}

/// Add the arguments and subcommands declared by `fields` to `cmd`.
fn add_fields(cmd: &mut CliCommand, fields: &Fields, types: &Types) -> Result<()> {
    let Fields::Named(fields) = fields else { return Ok(()) };
    for field in &fields.named {
        let metas = clap_metas(&field.attrs);
        if metas.iter().any(|m| is_word(m, "subcommand")) {
            if let Some(def) = types.enums.get(&extract_type_name(&field.ty)?) {
                add_subcommands(cmd, def, types)?;
            }
        } else if metas.iter().any(|m| is_word(m, "flatten")) {
            if let Some(def) = types.structs.get(&extract_type_name(&field.ty)?) {
                let first = cmd.args.len();
                add_fields(cmd, &def.fields, types)?;
                // `next_help_heading` holds for what has none of its own.
                if let Some(heading) = metas.iter().find_map(|m| str_value(m, "next_help_heading")) {
                    for arg in &mut cmd.args[first..] {
                        arg.heading.get_or_insert_with(|| heading.clone());
                    }
                }
            }
        } else if let Some(arg) = field_to_arg(field, &metas)? {
            cmd.args.push(arg);
        }
    }
    Ok(())
}

fn add_subcommands(cmd: &mut CliCommand, def: &syn::ItemEnum, types: &Types) -> Result<()> {
    for variant in &def.variants {
        if let Some(sub) = process_subcommand_variant(variant, &cmd.path, types)? {
            cmd.subcommands.push(sub);
        }
    }
    Ok(())
}

/// The command declared by a variant; `None` for a hidden one.
fn process_subcommand_variant(
    variant: &Variant,
    parent_path: &[String],
    types: &Types,
) -> Result<Option<CliCommand>> {
    let metas = clap_metas(&variant.attrs);
    if is_hidden(&metas) {
        return Ok(None);
    }
    let name = metas
        .iter()
        .find_map(|m| str_value(m, "name"))
        .unwrap_or_else(|| to_kebab_case(&variant.ident.to_string()));
    let (about, long_about) = extract_doc(&variant.attrs);
    let mut path = parent_path.to_vec();
    path.push(name.clone());
    let aliases = metas.iter().filter_map(|m| str_value(m, "visible_alias")).collect();
    let mut cmd = CliCommand { name, path, aliases, about, long_about, ..CliCommand::default() };

    match &variant.fields {
        Fields::Unit => {}
        named @ Fields::Named(_) => add_fields(&mut cmd, named, types)?,
        Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
            let type_name = extract_type_name(&fields.unnamed[0].ty)?;
            // Either an Args struct or a Subcommand enum.
            if let Some(def) = types.structs.get(&type_name) {
                add_fields(&mut cmd, &def.fields, types)?;
            } else if let Some(def) = types.enums.get(&type_name) {
                add_subcommands(&mut cmd, def, types)?;
            } else {
                return Err(anyhow!("Unknown type for newtype variant: {}", type_name));
            }
        }
        Fields::Unnamed(_) => return Err(anyhow!("Unsupported: multiple unnamed fields in variant")),
    }

    // `mut_arg("allocation", |a| a.short(None))`: the one change that a
    // variant makes to a flattened argument.
    for meta in &metas {
        if let Meta::List(list) = meta
            && list.path.is_ident("mut_arg")
        {
            let tokens = list.tokens.to_string().replace(' ', "");
            let without_short = tokens
                .strip_suffix(",|a|a.short(None)")
                .ok_or_else(|| anyhow!("Unsupported: mut_arg({tokens})"))?;
            for arg in cmd.args.iter_mut().filter(|a| format!("{:?}", a.name) == without_short) {
                arg.short = None;
            }
        }
    }

    Ok(Some(cmd))
}

/// The innermost type name, looking through `Option<…>` and `Box<…>`: an
/// optional subcommand beside positionals (`build`, `knob`) is declared as
/// `Option<BuildCommand>`, and the enum is what we need to descend into.
fn extract_type_name(ty: &Type) -> Result<String> {
    if let Type::Path(TypePath { path, .. }) = ty && let Some(segment) = path.segments.last() {
        let ident = segment.ident.to_string();
        if (ident == "Option" || ident == "Box")
            && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
            && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
        {
            return extract_type_name(inner);
        }
        return Ok(ident);
    }
    Err(anyhow!("Cannot extract type name"))
}

/// The argument declared by a field; `None` for one that the help never shows:
/// hidden, or not an argument at all (`skip`).
fn field_to_arg(field: &Field, metas: &[Meta]) -> Result<Option<CliArg>> {
    if is_hidden(metas) || metas.iter().any(|m| m.path().is_ident("skip")) {
        return Ok(None);
    }

    let name = field
        .ident
        .as_ref()
        .ok_or_else(|| anyhow!("Unnamed field"))?
        .to_string();

    // A bare `short` or `long` takes it from the field's name.
    let long = metas
        .iter()
        .find_map(|m| str_value(m, "long"))
        .or_else(|| metas.iter().any(|m| is_word(m, "long")).then(|| to_kebab_case(&name)));
    let short = metas
        .iter()
        .find_map(|m| match value(m, "short") {
            Some(Lit::Char(c)) => Some(c.value()),
            _ => None,
        })
        .or_else(|| metas.iter().any(|m| is_word(m, "short")).then(|| name.chars().next()).flatten());
    let (takes_value, required, multiple) = analyze_type(&field.ty);
    let default = metas.iter().find_map(|m| str_value(m, "default_value"));
    let required = (required && default.is_none()) || is_true(metas, "required");
    let (doc, long_help) = extract_doc(&field.attrs);

    Ok(Some(CliArg {
        positional: short.is_none() && long.is_none(),
        heading: metas.iter().find_map(|m| str_value(m, "help_heading")),
        value_name: metas.iter().find_map(|m| str_value(m, "value_name")),
        global: is_true(metas, "global"),
        help: metas.iter().find_map(|m| str_value(m, "help")).or(doc),
        name,
        short,
        long,
        required,
        takes_value,
        multiple,
        default,
        long_help,
    }))
}

/// Every item of a definition's clap attributes, in any of their spellings.
fn clap_metas(attrs: &[Attribute]) -> Vec<Meta> {
    let mut metas = Vec::new();
    for attr in attrs {
        if let Meta::List(list) = &attr.meta
            && ["clap", "command", "arg"].iter().any(|name| list.path.is_ident(name))
        {
            metas.extend(parse_clap_metas(list));
        }
    }
    metas
}

/// `NAME = LITERAL`.
fn value<'a>(meta: &'a Meta, name: &str) -> Option<&'a Lit> {
    match meta {
        Meta::NameValue(nv) if nv.path.is_ident(name) => match &nv.value {
            Expr::Lit(ExprLit { lit, .. }) => Some(lit),
            _ => None,
        },
        _ => None,
    }
}

fn str_value(meta: &Meta, name: &str) -> Option<String> {
    match value(meta, name) {
        Some(Lit::Str(s)) => Some(s.value()),
        _ => None,
    }
}

/// `NAME` by itself.
fn is_word(meta: &Meta, name: &str) -> bool {
    matches!(meta, Meta::Path(path) if path.is_ident(name))
}

fn is_true(metas: &[Meta], name: &str) -> bool {
    metas.iter().any(|m| matches!(value(m, name), Some(Lit::Bool(b)) if b.value()))
}

fn is_hidden(metas: &[Meta]) -> bool {
    is_true(metas, "hide")
}

fn parse_clap_metas(list: &syn::MetaList) -> Vec<Meta> {
    let mut metas = Vec::new();
    let mut item = proc_macro2::TokenStream::new();

    // Split on top-level commas of the token stream, never on the stringified
    // attribute: a `help = "one thing, then another"` literal carries commas
    // of its own, and cutting the text at them leaves two fragments that parse
    // as nothing — silently dropping that flag's whole description.
    for token in list.tokens.clone() {
        match &token {
            proc_macro2::TokenTree::Punct(p) if p.as_char() == ',' => {
                push_meta(&mut metas, std::mem::take(&mut item));
            }
            _ => item.extend(std::iter::once(token)),
        }
    }
    push_meta(&mut metas, item);

    metas
}

/// Keep whatever parses and ignore the rest: a clap attribute may hold items
/// that are not `Meta` at all (`num_args = 0..=1`), and one of those must not
/// cost us the items beside it.
fn push_meta(metas: &mut Vec<Meta>, tokens: proc_macro2::TokenStream) {
    if tokens.is_empty() {
        return;
    }
    if let Ok(meta) = syn::parse2::<Meta>(tokens) {
        metas.push(meta);
    }
}

fn analyze_type(ty: &Type) -> (bool, bool, bool) {
    match ty {
        Type::Path(TypePath { path, .. }) => {
            if let Some(segment) = path.segments.last() {
                let ident = &segment.ident;

                if ident == "bool" {
                    return (false, false, false);
                }

                if ident == "Option" {
                    if let PathArguments::AngleBracketed(args) = &segment.arguments
                        && let Some(GenericArgument::Type(inner_ty)) = args.args.first()
                    {
                        let (inner_takes, _, _) = analyze_type(inner_ty);
                        return (inner_takes || ident == "Option", false, false);
                    }
                    return (true, false, false);
                }

                if ident == "Vec" {
                    return (true, false, true);
                }

                // Default for other types
                return (true, true, false);
            }
        }
        _ => {
            // Default for non-path types
            return (true, true, false);
        }
    }
    (true, true, false)
}

fn extract_doc(attrs: &[Attribute]) -> (Option<String>, Option<String>) {
    let mut doc_lines = Vec::new();

    for attr in attrs {
        if attr.path().is_ident("doc")
            && let Meta::NameValue(nv) = &attr.meta
            && let syn::Expr::Lit(ExprLit { lit: Lit::Str(lit_str), .. }) = &nv.value
        {
            let doc = lit_str.value();
            doc_lines.push(doc);
        }
    }

    if doc_lines.is_empty() {
        return (None, None);
    }

    let full_doc = doc_lines.join("\n");
    let paragraphs: Vec<&str> = full_doc.split("\n\n").map(|s| s.trim()).collect();

    let short = paragraphs.first().map(|p| p.to_string());
    let long = paragraphs.get(1..).and_then(|rest| {
        if rest.is_empty() {
            None
        } else {
            Some(rest.join("\n\n"))
        }
    });

    (short, long)
}

fn to_kebab_case(s: &str) -> String {
    let mut result = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch == '_' {
            result.push('-');
        } else if i > 0 && ch.is_uppercase() {
            result.push('-');
            result.push(ch.to_lowercase().next().unwrap_or(ch));
        } else {
            result.push(ch.to_lowercase().next().unwrap_or(ch));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_kebab_case() {
        assert_eq!(to_kebab_case("mail_type"), "mail-type");
        assert_eq!(to_kebab_case("makeJobs"), "make-jobs");
        assert_eq!(to_kebab_case("simple"), "simple");
    }

    #[test]
    fn test_introspect_parses_args_rs() {
        // This test verifies that the introspect function can parse the actual args.rs file
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().expect("No parent of manifest dir");

        let result = introspect(repo_root);
        assert!(result.is_ok(), "Failed to introspect: {:?}", result.err());

        let model = result.unwrap();
        assert_eq!(model.root.name, "cactup", "Root command name should be 'cactup'");
        assert!(!model.root.path.is_empty(), "Root path should not be empty");
        assert_eq!(model.root.path[0], "cactup", "Root path should start with 'cactup'");

        // Verify that subcommands exist
        assert!(!model.root.subcommands.is_empty(), "Root should have subcommands");

        // Look for specific subcommands
        let subcommand_names: Vec<_> = model.root.subcommands.iter().map(|c| c.name.as_str()).collect();
        assert!(
            subcommand_names.contains(&"sim"),
            "Expected 'sim' subcommand, found: {:?}",
            subcommand_names
        );
        assert!(
            subcommand_names.contains(&"install"),
            "Expected 'install' subcommand, found: {:?}",
            subcommand_names
        );
        assert!(
            subcommand_names.contains(&"config"),
            "Expected 'config' subcommand, found: {:?}",
            subcommand_names
        );

        // Find the sim command and verify it has subcommands
        let sim_cmd = model
            .root
            .subcommands
            .iter()
            .find(|c| c.name == "sim")
            .expect("sim command not found");
        assert!(
            !sim_cmd.subcommands.is_empty(),
            "sim command should have subcommands"
        );

        let sim_subcommand_names: Vec<_> = sim_cmd.subcommands.iter().map(|c| c.name.as_str()).collect();
        assert!(
            sim_subcommand_names.contains(&"submit"),
            "Expected 'submit' subcommand under sim, found: {:?}",
            sim_subcommand_names
        );
        assert!(
            sim_subcommand_names.contains(&"run"),
            "Expected 'run' subcommand under sim, found: {:?}",
            sim_subcommand_names
        );
    }

    #[test]
    fn test_introspect_global_flags() {
        // Verify that global flags are parsed
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().expect("No parent of manifest dir");

        let model = introspect(repo_root).expect("Failed to introspect");

        // Root should have args (the global flags)
        assert!(!model.root.args.is_empty(), "Root should have args (global flags)");

        // Look for verbose flag
        let verbose_arg = model
            .root
            .args
            .iter()
            .find(|a| a.name == "verbose")
            .expect("verbose flag not found");
        assert_eq!(verbose_arg.short, Some('v'), "verbose should have short flag 'v'");
        assert_eq!(verbose_arg.long, Some("verbose".to_string()), "verbose should have long flag");
        assert!(!verbose_arg.takes_value, "verbose is a flag, should not take value");
        assert!(verbose_arg.global, "verbose should be a global flag");
    }

    #[test]
    fn test_introspect_topology_flags() {
        // Verify that flattened topology flags appear in sim submit
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().expect("No parent of manifest dir");

        let model = introspect(repo_root).expect("Failed to introspect");

        let sim_cmd = model
            .root
            .subcommands
            .iter()
            .find(|c| c.name == "sim")
            .expect("sim command not found");

        let submit_cmd = sim_cmd
            .subcommands
            .iter()
            .find(|c| c.name == "submit")
            .expect("submit command not found");

        // Should have flattened topology flags
        let _arg_names: Vec<_> = submit_cmd.args.iter().map(|a| a.name.as_str()).collect();

        // Check for nodes flag (short 'n', long "nodes")
        let nodes_arg = submit_cmd
            .args
            .iter()
            .find(|a| a.name == "nodes")
            .expect("nodes flag not found in sim submit");
        assert_eq!(nodes_arg.short, Some('n'), "nodes should have short flag 'n'");
        assert_eq!(nodes_arg.long, Some("nodes".to_string()), "nodes should have long flag");

        // Check for wall-time flag (short 'w')
        let wall_time_arg = submit_cmd
            .args
            .iter()
            .find(|a| a.name == "wall_time")
            .expect("wall_time flag not found in sim submit");
        assert_eq!(wall_time_arg.short, Some('w'), "wall_time should have short flag 'w'");
        assert_eq!(
            wall_time_arg.long,
            Some("wall-time".to_string()),
            "wall_time should have long flag 'wall-time'"
        );
    }

    fn command<'a>(root: &'a CliCommand, path: &str) -> &'a CliCommand {
        path.split(' ').fold(root, |cmd, name| {
            cmd.subcommands.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no {path}"))
        })
    }

    fn root() -> CliCommand {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        introspect(&repo_root).unwrap().root
    }

    /// The reference lists commands as cactup's help does.
    #[test]
    fn commands_are_grouped_and_sorted_like_the_help() {
        let root = root();
        let names = |cmd: &CliCommand, common| -> Vec<String> {
            cmd.subcommands.iter().filter(|c| c.common == common).map(|c| c.name.clone()).collect()
        };
        assert_eq!(names(&root, true), ["build", "config", "inst", "install", "show", "sim", "test"]);
        assert!(names(&root, false).is_sorted() && names(&root, false).contains(&"import".to_string()));
        assert!(root.subcommands[0].common && !root.subcommands.last().unwrap().common);
        assert_eq!(command(&root, "inst").aliases, ["installation"]);
        assert!(!root.examples.is_empty());
        assert_eq!(command(&root, "sim").usage, ["cactup sim <verb> [simulation] [options]"]);
        assert_eq!(command(&root, "cache").usage, ["cactup cache <verb> [arguments] [options]"]);
        assert!(names(command(&root, "cache"), true).is_empty());
        assert!(command(&root, "sim submit").usage.is_empty());
    }

    /// Only what the help shows, spelled as it parses.
    #[test]
    fn arguments_are_what_the_help_shows() {
        let root = root();
        let arg = |path: &str, name: &str| {
            command(&root, path).args.iter().find(|a| a.name == name).cloned()
        };
        // Hidden, and fields that are no arguments at all.
        assert!(arg("update", "mdb_from").is_none());
        assert!(arg("install", "bundle").is_none() && arg("install", "inputs_settled").is_none());
        // Positionals, and options with no short form.
        let sim = arg("sim show", "sim").unwrap();
        assert!(sim.positional && sim.required && sim.short.is_none() && sim.long.is_none());
        assert!(!arg("sim submit", "parfile").unwrap().required);
        assert!(arg("add", "packages").unwrap().required);
        let trace = root.args.iter().find(|a| a.name == "trace").unwrap();
        assert_eq!((trace.short, trace.long.as_deref()), (None, Some("trace")));
        // What does nothing in a command.
        assert!(arg("build submit", "nodes").is_some() && arg("build run", "nodes").is_none());
        assert!(arg("sim submit", "sim_dir").is_none() && arg("sim run", "sim_dir").is_none());
        assert!(arg("sim create", "sim_dir").is_some());
        assert_eq!(command(&root, "releases").globals, ["knob", "manifest-url", "trace", "no-validate-certs"]);
        assert_eq!(command(&root, "config").globals, ["verbose", "installation", "knob", "trace"]);
        // Flattened with `#[command(flatten)]`.
        assert!(arg("sim export", "describe").is_none() && arg("sim export", "summary").is_some());
        // Headings, and the `mut_arg` on `import`.
        assert_eq!(arg("sim submit", "nodes").unwrap().heading.as_deref(), Some("Job options"));
        assert_eq!(arg("sim submit", "config").unwrap().heading, None);
        assert_eq!(arg("import", "alias").unwrap().short, Some('a'));
        assert_eq!(arg("import", "allocation").unwrap().short, None);
        assert_eq!(arg("sim submit", "allocation").unwrap().short, Some('a'));
    }
}
