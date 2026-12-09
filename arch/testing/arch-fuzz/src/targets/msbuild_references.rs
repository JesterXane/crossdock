//! The MSBuild project-reference reader (`arch-msbuild`: an XML subset and the static `ProjectReference` rules).
//! Property (rule 19, robustness; MSBuild has no published conformance suite for this subset, and no reference
//! implementation is on rule 12's test-only list): every input is rejected with one of the crate's codes, or is
//! accepted with references whose `Include` holds none of the constructs the reader refuses to evaluate; reading is
//! deterministic.

use crate::Target;

pub const TARGET: Target = Target {
    name: "msbuild-references",
    run,
    accepts: |input| arch_msbuild::references(input).is_ok(),
    dictionary: &[
        b"<Project>",
        b"</Project>",
        b"<Project Sdk=\"Microsoft.NET.Sdk\">",
        b"<ItemGroup>",
        b"</ItemGroup>",
        b"<ItemGroup Condition=\"x\">",
        b"<ProjectReference Include=\"",
        b"\" />",
        b"</ProjectReference>",
        b"<Import Project=\"a\" />",
        b"<Target Name=\"T\">",
        b"</Target>",
        b"<PropertyGroup>",
        b"</PropertyGroup>",
        b"<!-- ",
        b" -->",
        b"--",
        b"<?xml version=\"1.0\"?>",
        b"<!DOCTYPE x>",
        b"<![CDATA[",
        b"]]>",
        b"&amp;",
        b"&lt;",
        b"&#65;",
        b"&",
        b"$(",
        b"@(",
        b"%",
        b";",
        b"*",
        b"..\\",
        b"../",
        b"'",
        b"\"",
        b"=",
        b"<",
        b">",
        b"/>",
        b"\xef\xbb\xbf",
        b"\xc3\xa9",
        b"\r\n",
    ],
    values: &[],
    max_len: arch_msbuild::MAX_LEN + 16,
};

const CODES: [&str; 4] = [
    arch_msbuild::code::ENCODING,
    arch_msbuild::code::TOO_LARGE,
    arch_msbuild::code::SYNTAX,
    arch_msbuild::code::UNSUPPORTED,
];

pub fn run(input: &[u8]) {
    let first = arch_msbuild::references(input);
    assert_eq!(
        first,
        arch_msbuild::references(input),
        "reading is not deterministic"
    );
    match first {
        Err(e) => assert!(CODES.contains(&e.code), "unknown error code {:?}", e.code),
        Ok(refs) => {
            for r in refs {
                assert!(
                    !r.include.trim().is_empty(),
                    "an empty Include was accepted"
                );
                for bad in [";", "*", "?", "$(", "@(", "%"] {
                    assert!(
                        !r.include.contains(bad),
                        "the Include {:?} holds {bad:?}",
                        r.include
                    );
                }
                assert!(r.pos.line >= 1 && r.pos.column >= 1);
            }
        }
    }
}
