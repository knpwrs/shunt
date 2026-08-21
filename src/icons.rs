use std::path::Path;

use ratatui::style::Color;

use crate::{agent_icons::AgentIcon, nerd_font};

pub(crate) const FALLBACK: &str = "\u{e795}";
pub(crate) const DEFAULT_COLOR: Color = Color::Rgb(184, 192, 204);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ProcessIcon {
    pub(crate) glyph: &'static str,
    pub(crate) color: Color,
    pub(crate) agent: Option<AgentIcon>,
}

pub(crate) fn for_process(process: &str) -> ProcessIcon {
    let key = process_key(process);
    let glyph = alias_key(&key)
        .or_else(|| versioned_alias_key(&key))
        .and_then(nerd_font::by_application_key)
        .or_else(|| nerd_font::by_application_key(&key))
        .unwrap_or(FALLBACK);
    ProcessIcon {
        glyph,
        color: color_for_process(&key),
        agent: agent_icon(&key),
    }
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

fn alias_key(process: &str) -> Option<&'static str> {
    Some(match process {
        "bash" => "bash",
        "zsh" => "shell",
        "fish" => "fish",
        "pwsh" | "powershell" => "powershell",
        "cmd" => "terminalcmd",
        "sh" | "dash" | "ksh" | "nu" | "nushell" | "xonsh" => "terminal",

        "vi" | "vim" | "kak" | "kakoune" => "vim",
        "nvim" | "neovim" => "neovim",
        "emacs" => "emacs",
        "nano" => "nano",
        "hx" | "helix" => "terminal",

        "python" | "python3" | "ipython" => "python",
        "node" | "nodejs" => "nodejssmall",
        "bun" => "bun",
        "deno" => "denojs",
        "ruby" | "irb" => "ruby",
        "perl" => "perl",
        "php" => "php",
        "lua" => "lua",
        "julia" => "julia",
        "java" | "jshell" => "java",
        "cargo" | "rustc" | "rustup" => "rust",
        "cplusplus" | "gplusplus" | "clangplusplus" => "cplusplus",
        "go" => "go",
        "ghci" => "haskell",
        "dotnet" => "dotnetcore",
        "elixir" | "iex" => "elixir",
        "erl" => "erlang",
        "racket" => "racket",
        "swift" => "swift",

        "git" | "lazygit" | "gitui" | "tig" | "jj" => "git",
        "gh" => "github",
        "docker" => "docker",
        "podman" => "podman",
        "kubectl" | "k9s" => "kubernetes",
        "terraform" | "tofu" => "terraform",
        "aws" => "aws",
        "gcloud" => "googlecloud",
        "az" => "azure",

        "psql" | "postgres" => "postgresql",
        "mysql" => "mysql",
        "sqlite3" => "sqlite",
        "rediscli" | "redisserver" => "redis",
        "mongo" | "mongosh" => "mongodb",

        "tmux" => "tmux",
        "ssh" | "mosh" => "ssh",
        "curl" | "wget" => "clouddownload",
        "make" => "makefile",
        "cmake" => "cmake",
        "jq" => "json",
        "rg" | "ripgrep" | "fd" => "search",
        "fzf" => "searchfuzzy",
        "zoxide" => "foldersync",
        "starship" => "sparkle",
        "ranger" | "yazi" | "lf" | "mc" => "folder",
        "ncdu" => "chartdonut",
        "man" => "bookopenpage",
        "less" => "filedocument",
        "top" | "htop" | "btop" => "monitoreye",
        "sleep" => "sleep",
        _ => return None,
    })
}

const VERSIONED_APPLICATIONS: &[(&str, &str)] = &[
    ("python", "python"),
    ("ruby", "ruby"),
    ("perl", "perl"),
    ("php", "php"),
    ("lua", "lua"),
    ("java", "java"),
    ("node", "nodejssmall"),
];

fn versioned_alias_key(process: &str) -> Option<&'static str> {
    versioned_application(process).map(|(_, application)| application)
}

fn versioned_application(process: &str) -> Option<(&'static str, &'static str)> {
    VERSIONED_APPLICATIONS
        .iter()
        .find(|(application, _)| {
            process.strip_prefix(application).is_some_and(|version| {
                !version.is_empty() && version.chars().all(|character| character.is_ascii_digit())
            })
        })
        .copied()
}

fn agent_icon(process: &str) -> Option<AgentIcon> {
    Some(match process {
        "aider" | "aiderchat" => AgentIcon::Aider,
        "amp" => AgentIcon::Amp,
        "claude" | "claudecode" => AgentIcon::Claude,
        "codex" | "codexcli" => AgentIcon::Codex,
        "copilot" | "githubcopilotcli" => AgentIcon::Copilot,
        "crush" => AgentIcon::Crush,
        "cursor" | "cursoragent" => AgentIcon::Cursor,
        "droid" => AgentIcon::Droid,
        "gemini" | "geminicli" => AgentIcon::Gemini,
        "goose" => AgentIcon::Goose,
        "kiro" | "kirocli" => AgentIcon::Kiro,
        "omp" => AgentIcon::Omp,
        "opencode" => AgentIcon::OpenCode,
        _ => return None,
    })
}

fn color_for_process(process: &str) -> Color {
    let process = versioned_application(process)
        .map(|(application, _)| application)
        .unwrap_or(process);
    match process {
        "bash" => Color::Rgb(78, 170, 37),
        "zsh" => Color::Rgb(116, 156, 205),
        "fish" => Color::Rgb(79, 190, 187),
        "pwsh" | "powershell" => Color::Rgb(83, 145, 254),
        "cmd" => Color::Rgb(204, 210, 220),
        "sh" | "dash" | "ksh" | "nu" | "nushell" | "xonsh" => Color::Rgb(148, 163, 184),

        "aider" | "aiderchat" => Color::Rgb(20, 176, 20),
        "amp" => Color::Rgb(226, 232, 216),
        "claude" | "claudecode" => Color::Rgb(217, 119, 87),
        "codex" | "codexcli" => Color::Rgb(116, 170, 156),
        "copilot" | "githubcopilotcli" => Color::Rgb(167, 139, 250),
        "crush" => Color::Rgb(255, 94, 219),
        "cursor" | "cursoragent" => Color::Rgb(228, 232, 238),
        "droid" => Color::Rgb(228, 232, 238),
        "gemini" | "geminicli" => Color::Rgb(142, 117, 178),
        "goose" => Color::Rgb(228, 232, 238),
        "kiro" | "kirocli" => Color::Rgb(139, 77, 255),
        "omp" => Color::Rgb(249, 115, 22),
        "opencode" => Color::Rgb(228, 232, 238),

        "vi" | "vim" | "kak" | "kakoune" => Color::Rgb(1, 152, 51),
        "nvim" | "neovim" => Color::Rgb(87, 171, 90),
        "emacs" => Color::Rgb(147, 100, 200),
        "nano" => Color::Rgb(61, 174, 233),
        "hx" | "helix" => Color::Rgb(196, 167, 231),

        "python" | "python3" | "ipython" => Color::Rgb(255, 212, 59),
        "node" | "nodejs" => Color::Rgb(104, 160, 99),
        "bun" => Color::Rgb(251, 240, 223),
        "deno" => Color::Rgb(210, 215, 222),
        "ruby" | "irb" => Color::Rgb(204, 52, 45),
        "perl" => Color::Rgb(57, 97, 155),
        "php" => Color::Rgb(137, 147, 190),
        "lua" => Color::Rgb(81, 103, 197),
        "julia" => Color::Rgb(149, 88, 178),
        "java" | "jshell" => Color::Rgb(232, 73, 45),
        "cargo" | "rustc" | "rustup" => Color::Rgb(222, 108, 58),
        "cplusplus" | "gplusplus" | "clangplusplus" => Color::Rgb(0, 122, 204),
        "go" => Color::Rgb(0, 173, 216),
        "ghci" => Color::Rgb(155, 114, 207),
        "dotnet" => Color::Rgb(137, 90, 246),
        "elixir" | "iex" => Color::Rgb(149, 93, 165),
        "erl" => Color::Rgb(180, 20, 60),
        "racket" => Color::Rgb(190, 49, 68),
        "swift" => Color::Rgb(240, 81, 56),

        "git" | "lazygit" | "gitui" | "tig" | "jj" => Color::Rgb(240, 80, 50),
        "gh" => Color::Rgb(220, 225, 232),
        "docker" => Color::Rgb(36, 150, 237),
        "podman" => Color::Rgb(137, 101, 203),
        "kubectl" | "k9s" => Color::Rgb(50, 108, 229),
        "terraform" | "tofu" => Color::Rgb(132, 90, 223),
        "aws" => Color::Rgb(255, 153, 0),
        "gcloud" => Color::Rgb(66, 133, 244),
        "az" => Color::Rgb(0, 120, 212),
        "ansible" => Color::Rgb(238, 0, 0),

        "psql" | "postgres" => Color::Rgb(51, 103, 145),
        "mysql" => Color::Rgb(68, 121, 161),
        "sqlite3" => Color::Rgb(0, 120, 170),
        "rediscli" | "redisserver" => Color::Rgb(220, 60, 50),
        "mongo" | "mongosh" => Color::Rgb(77, 179, 61),

        "tmux" => Color::Rgb(30, 180, 80),
        "ssh" | "mosh" => Color::Rgb(86, 170, 160),
        "curl" | "wget" => Color::Rgb(80, 160, 220),
        "make" | "cmake" => Color::Rgb(90, 145, 200),
        "jq" => Color::Rgb(238, 200, 76),
        "rg" | "ripgrep" | "fd" | "fzf" => Color::Rgb(86, 182, 194),
        "zoxide" => Color::Rgb(129, 204, 157),
        "starship" => Color::Rgb(192, 153, 255),
        "ranger" | "yazi" | "lf" | "mc" => Color::Rgb(230, 176, 68),
        "ncdu" | "top" | "htop" | "btop" => Color::Rgb(99, 192, 112),
        "man" | "less" => Color::Rgb(205, 180, 125),
        "sleep" => Color::Rgb(127, 156, 255),
        "npm" => Color::Rgb(203, 56, 55),
        "yarn" => Color::Rgb(44, 142, 187),
        "pnpm" => Color::Rgb(244, 145, 55),
        _ => DEFAULT_COLOR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(process: &str) -> &'static str {
        for_process(process).glyph
    }

    #[test]
    fn aliases_use_the_solidest_available_variants() {
        assert_eq!(
            glyph("/usr/local/bin/nvim"),
            nerd_font::by_name("linux-neovim").unwrap()
        );
        assert_eq!(glyph("sh"), nerd_font::by_name("dev-terminal").unwrap());
        assert_eq!(
            glyph("starship"),
            nerd_font::by_name("oct-sparkle_fill").unwrap()
        );
        assert_eq!(
            glyph("less"),
            nerd_font::by_name("md-file_document").unwrap()
        );
        assert_eq!(glyph("redis-cli"), nerd_font::by_name("dev-redis").unwrap());
    }

    #[test]
    fn zsh_uses_a_legacy_compatible_shell_glyph() {
        assert_eq!(glyph("zsh"), nerd_font::by_name("seti-shell").unwrap());
    }

    #[test]
    fn catalog_outline_keys_resolve_to_the_solid_variant() {
        assert_eq!(
            glyph("file-document-outline"),
            nerd_font::by_name("md-file_document").unwrap()
        );
    }

    #[test]
    fn versioned_and_punctuation_bearing_executables_resolve() {
        assert_eq!(
            glyph("python3.12"),
            nerd_font::by_name("fae-python").unwrap()
        );
        assert_eq!(glyph("c++"), nerd_font::by_name("dev-cplusplus").unwrap());
        assert_eq!(glyph("g++"), nerd_font::by_name("dev-cplusplus").unwrap());
        assert_eq!(
            glyph("clang++"),
            nerd_font::by_name("dev-cplusplus").unwrap()
        );
    }

    #[test]
    fn brand_colors_follow_process_families() {
        assert_eq!(for_process("python3.12").color, Color::Rgb(255, 212, 59));
        assert_eq!(for_process("nvim").color, Color::Rgb(87, 171, 90));
        assert_eq!(for_process("git").color, Color::Rgb(240, 80, 50));
        assert_eq!(for_process("docker").color, Color::Rgb(36, 150, 237));
        assert_eq!(for_process("redis-cli").color, Color::Rgb(220, 60, 50));
    }

    #[test]
    fn catalog_suffixes_use_curated_colors_when_available() {
        let icon = for_process("ansible");
        assert_eq!(icon.glyph, nerd_font::by_name("dev-ansible").unwrap());
        assert_eq!(icon.color, Color::Rgb(238, 0, 0));
    }

    #[test]
    fn popular_cli_agents_select_embedded_icons() {
        let agents = [
            ("aider", AgentIcon::Aider),
            ("amp", AgentIcon::Amp),
            ("/opt/homebrew/bin/claude", AgentIcon::Claude),
            ("claude-code", AgentIcon::Claude),
            ("codex", AgentIcon::Codex),
            ("github-copilot-cli", AgentIcon::Copilot),
            ("crush", AgentIcon::Crush),
            ("cursor-agent", AgentIcon::Cursor),
            ("droid", AgentIcon::Droid),
            ("gemini-cli", AgentIcon::Gemini),
            ("goose", AgentIcon::Goose),
            ("kiro-cli", AgentIcon::Kiro),
            ("omp", AgentIcon::Omp),
            ("opencode", AgentIcon::OpenCode),
        ];

        for (process, expected) in agents {
            assert_eq!(for_process(process).agent, Some(expected), "{process}");
        }
    }

    #[test]
    fn unknown_processes_use_neutral_terminal_treatment() {
        let icon = for_process("a-tool-without-a-nerd-font-glyph");
        assert_eq!(icon.glyph, FALLBACK);
        assert_eq!(icon.color, DEFAULT_COLOR);
        assert_eq!(icon.agent, None);
    }

    #[test]
    fn generated_catalog_contains_every_source_glyph() {
        assert_eq!(nerd_font::glyph_count(), 10_995);
        assert!(nerd_font::glyph_names_are_strictly_sorted());
        assert_eq!(nerd_font::by_name("dev-terminal"), Some(FALLBACK));
        assert!(nerd_font::by_name("weather-windy").is_some());
    }
}
