//! `arch-policygen`: see the library documentation and `arch-policygen --help`.
#![forbid(unsafe_code)]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = arch_policygen::run(&args, &mut std::io::stdout(), &mut std::io::stderr());
    std::process::exit(code);
}
