//! The crate-layering gate: a crate depends only on crates in its own layer or a lower one. It is the CrossDB
//! counterpart of the .NET `ModuleBoundaryTests`.

use std::fmt;

use crate::report::{Report, Rule};
use crate::workspace::{Dependency, Member, Workspace, normalize};

/// The engine layers, lowest first.
pub const ENGINE_LAYERS: [&str; 8] = [
    "platform",
    "storage",
    "transactions",
    "catalog",
    "query",
    "autonomy",
    "distribution",
    "interfaces",
];

/// A crate's layer, from `[package.metadata.crossdb] layer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// An engine layer; the number is its rank in [`ENGINE_LAYERS`].
    Engine(usize),
    /// Test crates (simulation, fuzzing, Jepsen, certification, benchmarks): may depend on any engine layer and on
    /// other test crates.
    Test,
    /// CI tools that never ship: may depend on other tools only.
    Tool,
    /// Demo programs for the visual demos: may depend on any crate.
    Demo,
}

impl Layer {
    pub fn parse(name: &str) -> Option<Layer> {
        if let Some(rank) = ENGINE_LAYERS.iter().position(|l| *l == name) {
            return Some(Layer::Engine(rank));
        }
        match name {
            "test" => Some(Layer::Test),
            "tool" => Some(Layer::Tool),
            "demo" => Some(Layer::Demo),
            _ => None,
        }
    }

    /// Whether a crate in `self` may depend on a crate in `to`.
    pub fn may_depend_on(self, to: Layer) -> bool {
        match (self, to) {
            (Layer::Engine(from), Layer::Engine(to)) => to <= from,
            (Layer::Engine(_), _) => false,
            (Layer::Test, Layer::Engine(_) | Layer::Test) => true,
            (Layer::Test, _) => false,
            (Layer::Tool, Layer::Tool) => true,
            (Layer::Tool, _) => false,
            (Layer::Demo, _) => true,
        }
    }
}

impl fmt::Display for Layer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Layer::Engine(rank) => write!(f, "{}, layer {rank}", ENGINE_LAYERS[*rank]),
            Layer::Test => f.write_str("test"),
            Layer::Tool => f.write_str("tool"),
            Layer::Demo => f.write_str("demo"),
        }
    }
}

/// The member a dependency points to, if it is a path dependency on a member (directly or through
/// `[workspace.dependencies]`). Anything else is the std-only gate's concern.
pub fn target<'a>(ws: &'a Workspace, from: &Member, dep: &Dependency) -> Option<&'a Member> {
    let spec = dep.spec.as_table()?;
    let dir = if spec.get("workspace").and_then(|e| e.value.as_bool()) == Some(true) {
        let root_spec = ws
            .manifest
            .get("workspace")?
            .value
            .as_table()?
            .get("dependencies")?
            .value
            .as_table()?
            .get(&dep.key)?
            .value
            .as_table()?;
        normalize(&ws.root.join(root_spec.get("path")?.value.as_str()?))
    } else {
        normalize(&from.dir.join(spec.get("path")?.value.as_str()?))
    };
    ws.members.iter().find(|m| m.dir == dir)
}

fn layer_of(member: &Member, report: &mut Report) -> Option<Layer> {
    match &member.layer {
        None => {
            report.add(
                Rule::Layering,
                member.manifest_file(),
                None,
                format!(
                    "{} declares no layer. Add [package.metadata.crossdb] layer = \"...\" with one of: {}, test, tool, demo.",
                    member.name,
                    ENGINE_LAYERS.join(", ")
                ),
            );
            None
        }
        Some((name, line)) => {
            let layer = Layer::parse(name);
            if layer.is_none() {
                report.add(
                    Rule::Layering,
                    member.manifest_file(),
                    Some(*line),
                    format!(
                        "{} declares the unknown layer \"{name}\". Use one of: {}, test, tool, demo.",
                        member.name,
                        ENGINE_LAYERS.join(", ")
                    ),
                );
            }
            layer
        }
    }
}

pub fn check(ws: &Workspace, report: &mut Report) {
    let mut scratch = Report::default();
    for member in &ws.members {
        let Some(from) = layer_of(member, report) else {
            continue;
        };
        for dep in &member.dependencies {
            let Some(to_member) = target(ws, member, dep) else {
                continue;
            };
            // A missing or unknown layer on the target is reported once, for the target itself.
            let Some(to) = layer_of(to_member, &mut scratch) else {
                continue;
            };
            if !from.may_depend_on(to) {
                report.add(
                    Rule::Layering,
                    member.manifest_file(),
                    Some(dep.line),
                    format!(
                        "{} ({from}) depends on {} ({to}) in {}. {}",
                        member.name,
                        to_member.name,
                        dep.table,
                        rule_text(from)
                    ),
                );
            }
        }
    }
}

fn rule_text(from: Layer) -> String {
    match from {
        Layer::Engine(_) => format!(
            "An engine crate may depend only on crates in its own layer or a lower one ({}); never on test, tool or demo crates. Move the shared code down a layer, or reverse the dependency.",
            ENGINE_LAYERS.join(" < ")
        ),
        Layer::Test => "A test crate may depend only on engine crates and other test crates.".to_string(),
        Layer::Tool => "A tool crate never ships and may depend only on other tool crates, never on the engine.".to_string(),
        Layer::Demo => unreachable!("demo crates may depend on anything"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_layers_depend_downwards_only() {
        let platform = Layer::parse("platform").unwrap();
        let storage = Layer::parse("storage").unwrap();
        let interfaces = Layer::parse("interfaces").unwrap();
        assert!(storage.may_depend_on(platform));
        assert!(storage.may_depend_on(storage));
        assert!(!platform.may_depend_on(storage));
        assert!(!storage.may_depend_on(interfaces));
        assert!(interfaces.may_depend_on(platform));
        for other in [Layer::Test, Layer::Tool, Layer::Demo] {
            assert!(!interfaces.may_depend_on(other));
        }
    }

    #[test]
    fn test_tool_and_demo_rules() {
        let query = Layer::parse("query").unwrap();
        assert!(Layer::Test.may_depend_on(query));
        assert!(Layer::Test.may_depend_on(Layer::Test));
        assert!(!Layer::Test.may_depend_on(Layer::Tool));
        assert!(Layer::Tool.may_depend_on(Layer::Tool));
        assert!(!Layer::Tool.may_depend_on(query));
        assert!(Layer::Demo.may_depend_on(Layer::Tool));
        assert!(Layer::Demo.may_depend_on(query));
        assert_eq!(Layer::parse("nope"), None);
        assert_eq!(query.to_string(), "query, layer 4");
    }
}
