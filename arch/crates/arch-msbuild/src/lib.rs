//! `arch-msbuild`: the project references of an MSBuild project file, for `arch-fitness`'s declared-equals-actual
//! check (ARCH 1, JAM-668). Written with the standard library only (rule 12).
//!
//! MSBuild evaluates properties, conditions, imports and wildcards before it knows a project's references
//! (<https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-items>). This crate does not evaluate any of them.
//! It reads the static `ProjectReference` items of one file and fails closed, with an `unsupported` error, on every
//! construct that could change the result without being read exactly:
//!
//! - an `Import` or `ImportGroup` element anywhere;
//! - an `ImportDirectoryBuildProps` or `ImportDirectoryBuildTargets` property, which turns MSBuild's search for
//!   `Directory.Build.props` and `Directory.Build.targets` off
//!   (<https://learn.microsoft.com/en-us/visualstudio/msbuild/customize-by-directory>);
//! - a `ProjectReference` anywhere but directly in an `ItemGroup` directly in the root `Project` (for example inside
//!   a `Target` or a `Choose`);
//! - a `Condition` on that `ItemGroup`, or a `Condition`, `Update`, `Remove` or `Exclude` on the `ProjectReference`;
//! - an `Include` that is empty or contains `;`, `*`, `?`, `$(`, `@(` or `%` (several items, wildcards, property,
//!   item or metadata expansion, and MSBuild escapes), except one exact prefix: `$(MSBuildThisFileDirectory)`, the
//!   folder of the file that declares the item, with its trailing separator (MSBuild reserved properties,
//!   <https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-reserved-and-well-known-properties>). It is read
//!   exactly (ARCH 8, JAM-675, decision 37): [`Reference::this_file_dir`] says the rest of the path is relative to the
//!   declaring file's folder.
//!
//! A reference with `OutputItemType="Analyzer"` and `ReferenceOutputAssembly="false"` loads the referenced project's
//! assembly into the compiler as an analyzer and does not reference it ([`Reference::analyzer`]; ARCH 8, decision 37;
//! <https://learn.microsoft.com/en-us/visualstudio/msbuild/common-msbuild-project-items#projectreference>).
//!
//! Which files a project imports (`Directory.Build.props` and `.targets`) is the caller's business: see
//! `arch-fitness`. An `Include` path is relative to the project file's folder even in an imported file (the MSBuild
//! items page, above), so [`references`] returns it as written and the caller resolves it against the project, or,
//! when [`Reference::this_file_dir`] is set, against the declaring file's folder.
#![forbid(unsafe_code)]

pub mod xml;

pub use decl_lex::{Error, Pos};

/// The largest project file read, in bytes.
pub const MAX_LEN: usize = 1024 * 1024;

/// The stable error codes.
pub mod code {
    /// Invalid UTF-8.
    pub const ENCODING: &str = "encoding";
    /// Larger than [`super::MAX_LEN`].
    pub const TOO_LARGE: &str = "too-large";
    /// Not well-formed in the XML subset.
    pub const SYNTAX: &str = "syntax";
    /// Well-formed, but not something this crate reads exactly.
    pub const UNSUPPORTED: &str = "unsupported";
}

/// The one property an `Include` may start with.
pub const THIS_FILE_DIR: &str = "$(MSBuildThisFileDirectory)";

/// One static `ProjectReference`: its `Include` as written (MSBuild accepts `\` and `/`), without a leading
/// [`THIS_FILE_DIR`], and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub include: String,
    pub pos: Pos,
    /// The `Include` started with [`THIS_FILE_DIR`]: `include` is relative to the declaring file's folder.
    pub this_file_dir: bool,
    /// `OutputItemType="Analyzer"` and `ReferenceOutputAssembly="false"`: a compiler analyzer, not a reference.
    pub analyzer: bool,
}

impl Reference {
    /// The `Include` with `/` separators, still relative to the project file's folder.
    pub fn path(&self) -> String {
        self.include.replace('\\', "/")
    }
}

/// The project references of one MSBuild file (a project, or a file it imports such as `Directory.Build.props`).
pub fn references(bytes: &[u8]) -> Result<Vec<Reference>, Error> {
    if bytes.len() > MAX_LEN {
        return Err(Error::new(
            code::TOO_LARGE,
            Pos::new(1, 1),
            format!("the file is {} bytes; the limit is {MAX_LEN}", bytes.len()),
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|e| {
        let before = &bytes[..e.valid_up_to()];
        let line = before.iter().filter(|&&c| c == b'\n').count() + 1;
        let start = before
            .iter()
            .rposition(|&c| c == b'\n')
            .map_or(0, |p| p + 1);
        Error::new(
            code::ENCODING,
            Pos::new(sat(line), sat(before.len() - start + 1)),
            "the file is not valid UTF-8",
        )
    })?;
    let root = xml::parse(text)?;
    if root.name != "Project" {
        return Err(Error::new(
            code::UNSUPPORTED,
            root.pos,
            format!(
                "the root element is {}; an MSBuild file's root is Project",
                root.name
            ),
        ));
    }
    let mut out = Vec::new();
    walk(&root, &[], &mut out)?;
    Ok(out)
}

/// Visits every element below `el`, with the names of its ancestors from the root (`path`).
fn walk(el: &xml::Element, path: &[&str], out: &mut Vec<Reference>) -> Result<(), Error> {
    let mut here: Vec<&str> = path.to_vec();
    here.push(&el.name);
    for child in &el.children {
        match child.name.as_str() {
            "Import" | "ImportGroup" => {
                return Err(unsupported(
                    child.pos,
                    format!(
                        "{} is not evaluated; arch-fitness cannot know what it adds",
                        child.name
                    ),
                ));
            }
            "ImportDirectoryBuildProps" | "ImportDirectoryBuildTargets" => {
                return Err(unsupported(
                    child.pos,
                    format!(
                        "{} changes which Directory.Build files MSBuild imports, and is not evaluated",
                        child.name
                    ),
                ));
            }
            "ProjectReference" => {
                if here != ["Project", "ItemGroup"] {
                    return Err(unsupported(
                        child.pos,
                        format!(
                            "a ProjectReference must be directly in an ItemGroup directly in Project, not in {}",
                            here.join("/")
                        ),
                    ));
                }
                if let Some(c) = el.attr("Condition") {
                    return Err(unsupported(
                        c.pos,
                        "a Condition on an ItemGroup holding a ProjectReference is not evaluated",
                    ));
                }
                out.push(reference(child)?);
            }
            _ => {}
        }
        walk(child, &here, out)?;
    }
    Ok(())
}

fn reference(el: &xml::Element) -> Result<Reference, Error> {
    for name in ["Condition", "Update", "Remove", "Exclude"] {
        if let Some(a) = el.attr(name) {
            return Err(unsupported(
                a.pos,
                format!("{name} on a ProjectReference is not evaluated"),
            ));
        }
    }
    let Some(include) = el.attr("Include") else {
        return Err(unsupported(el.pos, "a ProjectReference needs an Include"));
    };
    let (this_file_dir, v) = match include.value.trim_start().strip_prefix(THIS_FILE_DIR) {
        Some(rest) => (true, rest),
        None => (false, include.value.as_str()),
    };
    if v.trim().is_empty() {
        return Err(unsupported(include.pos, "the Include is empty"));
    }
    for (bad, what) in [
        (";", "several items"),
        ("*", "a wildcard"),
        ("?", "a wildcard"),
        ("$(", "a property"),
        ("@(", "an item list"),
        ("%", "metadata or an MSBuild escape"),
    ] {
        if v.contains(bad) {
            return Err(unsupported(
                include.pos,
                format!("the Include {v:?} contains {bad:?} ({what}), which is not evaluated"),
            ));
        }
    }
    let is = |name: &str, want: &str| {
        el.attr(name)
            .is_some_and(|a| a.value.trim().eq_ignore_ascii_case(want))
    };
    Ok(Reference {
        include: v.trim().to_string(),
        pos: include.pos,
        this_file_dir,
        analyzer: is("OutputItemType", "Analyzer") && is("ReferenceOutputAssembly", "false"),
    })
}

fn unsupported(pos: Pos, message: impl Into<String>) -> Error {
    Error::new(code::UNSUPPORTED, pos, message)
}

fn sat(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(text: &str) -> Result<Vec<String>, (&'static str, Pos)> {
        references(text.as_bytes())
            .map(|v| v.iter().map(Reference::path).collect())
            .map_err(|e| (e.code, e.pos))
    }

    #[test]
    fn reads_static_references() {
        let r = refs(
            "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <ItemGroup>\n    <ProjectReference Include=\"..\\..\\Crossdock.Contracts\\Crossdock.Contracts.csproj\" />\n    <ProjectReference Include=\"../B/B.csproj\" PrivateAssets=\"all\"><Name>x</Name></ProjectReference>\n  </ItemGroup>\n  <ItemGroup><PackageReference Include=\"X\" Version=\"1\" Condition=\"'a'=='b'\" /></ItemGroup>\n  <PropertyGroup Condition=\"x\"><A>$(B)</A></PropertyGroup>\n</Project>\n",
        )
        .unwrap();
        assert_eq!(
            r,
            [
                "../../Crossdock.Contracts/Crossdock.Contracts.csproj",
                "../B/B.csproj"
            ]
        );
        assert_eq!(refs("<Project/>").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn this_file_dir_and_analyzers() {
        let r = references(b"<Project><ItemGroup>\n  <ProjectReference Include=\"$(MSBuildThisFileDirectory)src/A/A.csproj\" OutputItemType=\"Analyzer\" ReferenceOutputAssembly=\"false\" />\n  <ProjectReference Include=\"../B/B.csproj\" OutputItemType=\"Analyzer\" />\n</ItemGroup></Project>").unwrap();
        assert_eq!(r[0].path(), "src/A/A.csproj");
        assert!(r[0].this_file_dir && r[0].analyzer);
        assert_eq!(r[1].path(), "../B/B.csproj");
        assert!(
            !r[1].this_file_dir && !r[1].analyzer,
            "an analyzer that is also referenced is a reference"
        );
        // Any other property, or the prefix anywhere but the start, is still refused.
        for c in [
            "<Project><ItemGroup><ProjectReference Include='$(MSBuildProjectDirectory)a.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='a/$(MSBuildThisFileDirectory)b.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='$(MSBuildThisFileDirectory)$(X)b.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='$(MSBuildThisFileDirectory)'/></ItemGroup></Project>",
        ] {
            assert_eq!(refs(c).unwrap_err().0, code::UNSUPPORTED, "{c}");
        }
    }

    #[test]
    fn reports_the_include_position() {
        let r = references(b"<Project>\n<ItemGroup>\n  <ProjectReference Include='a.csproj'/>\n</ItemGroup>\n</Project>").unwrap();
        assert_eq!(r[0].pos, Pos::new(3, 21));
    }

    #[test]
    fn fails_closed_on_what_it_does_not_evaluate() {
        let cases = [
            "<Project><Import Project='x.props'/></Project>",
            "<Project><ImportGroup/></Project>",
            "<Project><PropertyGroup><ImportDirectoryBuildProps>false</ImportDirectoryBuildProps></PropertyGroup></Project>",
            "<Project><Target Name='T'><ItemGroup><ProjectReference Include='a.csproj'/></ItemGroup></Target></Project>",
            "<Project><Choose><When Condition='x'><ItemGroup><ProjectReference Include='a.csproj'/></ItemGroup></When></Choose></Project>",
            "<Project><ItemGroup Condition='x'><ProjectReference Include='a.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='a.csproj' Condition='x'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Update='a.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='a.csproj' Remove='b'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='*.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='a.csproj;b.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='$(Root)a.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='a%3Bb.csproj'/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference Include='  '/></ItemGroup></Project>",
            "<Project><ItemGroup><ProjectReference/></ItemGroup></Project>",
            "<Other/>",
        ];
        for c in cases {
            assert_eq!(refs(c).unwrap_err().0, code::UNSUPPORTED, "{c}");
        }
    }

    #[test]
    fn rejects_bad_bytes() {
        assert_eq!(
            references(b"<Project>\n\xFF</Project>").unwrap_err().pos,
            Pos::new(2, 1)
        );
        assert_eq!(
            references(&vec![b' '; MAX_LEN + 1]).unwrap_err().code,
            code::TOO_LARGE
        );
    }
}
