//! Command-line flags for `arch-run`'s commands: `--name value` pairs, each command listing the flags it takes.
//! Every flag is checked before anything runs, and a bad one stops the command (decision 42).

/// How often a flag may appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Times {
    /// At most once.
    Once,
    /// Any number of times, in order.
    Many,
}

/// The flags a command was given.
#[derive(Debug, Default)]
pub struct Flags {
    given: Vec<(&'static str, String)>,
}

impl Flags {
    /// Reads `args` against the command's flags. Refuses an unknown flag, a flag with no value, a value that is
    /// another flag, a `Once` flag given twice, and a positional argument.
    pub fn parse(args: &[String], known: &[(&'static str, Times)]) -> Result<Flags, String> {
        let mut given: Vec<(&'static str, String)> = Vec::new();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let Some(name) = a.strip_prefix("--") else {
                return Err(format!("unexpected argument {a:?}"));
            };
            let Some(&(name, times)) = known.iter().find(|(n, _)| *n == name) else {
                return Err(format!("unknown flag --{name}"));
            };
            let value = it
                .next()
                .filter(|v| !v.starts_with("--"))
                .ok_or_else(|| format!("--{name} needs a value"))?;
            if times == Times::Once && given.iter().any(|(n, _)| *n == name) {
                return Err(format!("--{name} is given twice"));
            }
            given.push((name, value.clone()));
        }
        Ok(Flags { given })
    }

    /// The value of a flag given at most once.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.given
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The value of a flag that must be given.
    pub fn required(&self, name: &str) -> Result<&str, String> {
        self.get(name)
            .ok_or_else(|| format!("--{name} is required"))
    }

    /// Every value of a repeatable flag, in the order given.
    pub fn all(&self, name: &str) -> Vec<&str> {
        self.given
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// A flag's value as a number, or `default` if it is not given.
    pub fn number<T: std::str::FromStr>(&self, name: &str, default: T) -> Result<T, String> {
        match self.get(name) {
            None => Ok(default),
            Some(v) => v
                .parse()
                .map_err(|_| format!("--{name} {v:?} is not a number in range")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: &[(&str, Times)] = &[("state", Times::Once), ("volume", Times::Many)];

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_are_read_and_checked() {
        let f = Flags::parse(
            &args(&["--state", "/s", "--volume", "a", "--volume", "b"]),
            KNOWN,
        )
        .unwrap();
        assert_eq!(f.get("state"), Some("/s"));
        assert_eq!(f.all("volume"), ["a", "b"]);
        assert_eq!(f.required("volume"), Ok("a"));
        assert_eq!(f.number("nothing", 7u32), Ok(7));
        for (bad, why) in [
            (&["--state"][..], "--state needs a value"),
            (&["--state", "--volume"], "--state needs a value"),
            (&["--state", "a", "--state", "b"], "--state is given twice"),
            (&["--nope", "x"], "unknown flag --nope"),
            (&["loose"], "unexpected argument \"loose\""),
        ] {
            assert_eq!(Flags::parse(&args(bad), KNOWN).unwrap_err(), why);
        }
        let f = Flags::parse(&args(&["--state", "x"]), KNOWN).unwrap();
        assert!(f.number::<u32>("state", 0).is_err());
        assert_eq!(f.required("volume").unwrap_err(), "--volume is required");
    }
}
