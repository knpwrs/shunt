use std::path::Path;

use crate::nerd_font;

pub(crate) const FALLBACK: &str = "\u{ea85}";

pub(crate) fn for_process(process: &str) -> &'static str {
    let key = process_key(process);
    alias_name(&key)
        .or_else(|| versioned_alias_name(&key))
        .and_then(nerd_font::by_name)
        .or_else(|| nerd_font::by_application_key(&key))
        .unwrap_or(FALLBACK)
}

fn process_key(process: &str) -> String {
    let executable = Path::new(process)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(process);
    let executable = executable.to_ascii_lowercase();
    let executable = executable.strip_suffix(".exe").unwrap_or(&executable);
    let mut key = String::with_capacity(executable.len());
    for character in executable.chars() {
        match character {
            character if character.is_ascii_alphanumeric() => key.push(character),
            '+' => key.push_str("plus"),
            '#' => key.push_str("sharp"),
            _ => {}
        }
    }
    key
}

fn alias_name(process: &str) -> Option<&'static str> {
    Some(match process {
        "bash" => "dev-bash",
        "zsh" => "dev-zsh",
        "fish" => "md-fish",
        "pwsh" | "powershell" => "dev-powershell",
        "cmd" => "cod-terminal_cmd",
        "sh" | "dash" | "ksh" | "nu" | "nushell" | "xonsh" => "cod-terminal",

        "vi" | "vim" | "kak" | "kakoune" => "dev-vim",
        "nvim" | "neovim" => "dev-neovim",
        "emacs" => "dev-emacs",
        "nano" => "dev-nano",
        "hx" | "helix" => "cod-terminal",

        "python" | "python3" | "ipython" => "dev-python",
        "node" | "nodejs" => "dev-nodejs_small",
        "bun" => "dev-bun",
        "deno" => "dev-denojs",
        "ruby" | "irb" => "dev-ruby",
        "perl" => "dev-perl",
        "php" => "dev-php",
        "lua" => "dev-lua",
        "julia" => "dev-julia",
        "java" | "jshell" => "dev-java",
        "cargo" | "rustc" | "rustup" => "dev-rust",
        "cplusplus" | "gplusplus" | "clangplusplus" => "dev-cplusplus",
        "go" => "dev-go",
        "ghci" => "dev-haskell",
        "dotnet" => "dev-dotnetcore",
        "elixir" | "iex" => "dev-elixir",
        "erl" => "dev-erlang",
        "racket" => "dev-racket",
        "swift" => "dev-swift",

        "git" | "lazygit" | "gitui" | "tig" | "jj" => "dev-git",
        "gh" => "dev-github",
        "docker" => "dev-docker",
        "podman" => "dev-podman",
        "kubectl" | "k9s" => "dev-kubernetes",
        "terraform" | "tofu" => "dev-terraform",
        "aws" => "dev-aws",
        "gcloud" => "md-google_cloud",
        "az" => "dev-azure",

        "psql" | "postgres" => "dev-postgresql",
        "mysql" => "dev-mysql",
        "sqlite3" => "dev-sqlite",
        "rediscli" | "redisserver" => "dev-redis",
        "mongo" | "mongosh" => "dev-mongodb",

        "tmux" => "dev-tmux",
        "ssh" | "mosh" => "dev-ssh",
        "curl" | "wget" => "md-cloud_download",
        "make" => "seti-makefile",
        "cmake" => "dev-cmake",
        "jq" => "dev-json",
        "rg" | "ripgrep" | "fd" => "cod-search",
        "fzf" => "cod-search_fuzzy",
        "zoxide" => "md-folder_sync",
        "starship" => "cod-sparkle",
        "ranger" | "yazi" | "lf" | "mc" => "md-folder",
        "ncdu" => "md-chart_donut",
        "man" => "md-book_open_page_variant",
        "less" => "md-file_document_outline",
        "top" | "htop" | "btop" => "md-monitor_eye",
        "sleep" => "md-sleep",
        _ => return None,
    })
}

fn versioned_alias_name(process: &str) -> Option<&'static str> {
    const VERSIONED_APPLICATIONS: &[(&str, &str)] = &[
        ("python", "dev-python"),
        ("ruby", "dev-ruby"),
        ("perl", "dev-perl"),
        ("php", "dev-php"),
        ("lua", "dev-lua"),
        ("java", "dev-java"),
        ("node", "dev-nodejs_small"),
    ];

    VERSIONED_APPLICATIONS
        .iter()
        .find(|(application, _)| {
            process.strip_prefix(application).is_some_and(|version| {
                !version.is_empty() && version.chars().all(|character| character.is_ascii_digit())
            })
        })
        .map(|(_, glyph)| *glyph)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_shells_editors_and_terminal_tools() {
        assert_eq!(for_process("zsh"), nerd_font::by_name("dev-zsh").unwrap());
        assert_eq!(
            for_process("/usr/local/bin/nvim"),
            nerd_font::by_name("dev-neovim").unwrap()
        );
        assert_eq!(
            for_process("redis-cli"),
            nerd_font::by_name("dev-redis").unwrap()
        );
    }

    #[test]
    fn versioned_and_punctuation_bearing_executables_resolve() {
        assert_eq!(
            for_process("python3.12"),
            nerd_font::by_name("dev-python").unwrap()
        );
        assert_eq!(
            for_process("c++"),
            nerd_font::by_name("dev-cplusplus").unwrap()
        );
        assert_eq!(
            for_process("g++"),
            nerd_font::by_name("dev-cplusplus").unwrap()
        );
        assert_eq!(
            for_process("clang++"),
            nerd_font::by_name("dev-cplusplus").unwrap()
        );
    }

    #[test]
    fn catalog_suffixes_cover_unaliased_applications() {
        assert_eq!(
            for_process("ansible"),
            nerd_font::by_name("dev-ansible").unwrap()
        );
    }

    #[test]
    fn unknown_processes_use_the_terminal_fallback() {
        assert_eq!(for_process("a-tool-without-a-nerd-font-glyph"), FALLBACK);
    }

    #[test]
    fn generated_catalog_contains_every_source_glyph() {
        assert_eq!(nerd_font::glyph_count(), 10_995);
        assert!(nerd_font::glyph_names_are_strictly_sorted());
        assert_eq!(nerd_font::by_name("cod-terminal"), Some(FALLBACK));
        assert!(nerd_font::by_name("weather-windy").is_some());
    }
}
