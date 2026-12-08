---
paths:
  - "**/*.csproj"
  - "**/*.props"
  - "**/Cargo.toml"
  - "**/Cargo.lock"
  - ".github/workflows/**"
  - ".config/dotnet-tools.json"
  - "global.json"
  - "**/rust-toolchain.toml"
  - ".gitattributes"
  - "**/package.json"
---

# Dependencies (rule 12)

Before you add or change any package, crate, tool or GitHub Action, read `docs/allowed-dependencies.md`. Only what is listed there is allowed. Adding anything to that list needs the user's approval, and the request comes before the download.
