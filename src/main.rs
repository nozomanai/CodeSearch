use anyhow::Result;
use clap::{Args, Parser, Subcommand, ValueEnum};
use codesearch::{Config, IgnoreRules, SearchFormat, SearchRequest, Service, mcp};
use std::{path::PathBuf, sync::Arc, time::Duration};

#[derive(Parser)]
#[command(
    name = "codesearch",
    version,
    about = "Fast local code search. Default command: serve (MCP over stdio)."
)]
struct Cli {
    /// A project directory. Repeat to search multiple projects. Defaults to cwd if no roots.
    #[arg(long, alias = "root", global = true, value_name = "DIR")]
    project_root: Vec<PathBuf>,
    /// Optional engine directory. Engine hits follow game projects.
    #[arg(long, global = true, value_name = "DIR")]
    engine_root: Vec<PathBuf>,
    /// Replace the default source extensions, for example cpp,h,inl.
    #[arg(
        long,
        alias = "ext",
        global = true,
        value_delimiter = ',',
        value_name = "LIST"
    )]
    extensions: Vec<String>,
    /// Exclude a project-relative glob. May be repeated.
    #[arg(long, global = true, value_name = "GLOB")]
    exclude: Vec<String>,
    /// Skip this directory name at any depth. May be repeated.
    #[arg(long, global = true, value_name = "NAME")]
    exclude_dir: Vec<String>,
    /// Start with empty directory and glob lists before applying exclusions.
    #[arg(long, global = true)]
    no_default_excludes: bool,
    /// Skip files larger than this size in MiB.
    #[arg(long, default_value_t = 32, global = true, value_parser = clap::value_parser!(u64).range(1..=1024))]
    max_file_mib: u64,
    /// Index worker count (default: up to 8).
    #[arg(long, short, global = true)]
    jobs: Option<usize>,
    /// Disable filesystem monitoring. One-shot commands never watch.
    #[arg(long, global = true, alias = "no-watch-index")]
    no_watch: bool,
    /// Client-facing transport. No HTTP listener.
    #[arg(long, global = true, value_enum, default_value_t = Transport::Stdio)]
    transport: Transport,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Transport {
    Stdio,
}

#[derive(Subcommand)]
enum Command {
    /// Start the long-lived MCP stdio server (default).
    Serve,
    /// Own a shared index on a local Windows named pipe. Run in the foreground.
    #[cfg(windows)]
    Host { name: String },
    /// Relay MCP stdio to an already running local host, without building an index.
    #[cfg(windows)]
    Connect { name: String },
    /// Build an in-memory index once, print statistics and exit.
    Index,
    /// Build and query once for diagnostics. Prefer serve for repeated searches.
    Search(Query),
}

#[derive(Args)]
struct Query {
    /// Literal single-line text to find.
    query: String,
    /// Also match this literal. Repeat for up to 8 terms including the first.
    #[arg(long = "or", value_name = "TEXT")]
    alternatives: Vec<String>,
    /// Fold ASCII letter case.
    #[arg(short = 'i', long)]
    ignore_case: bool,
    /// Match only at C/C++ identifier boundaries.
    #[arg(short = 'w', long)]
    whole_word: bool,
    /// Restrict to a specific root by its directory name.
    #[arg(long)]
    root_name: Option<String>,
    /// Restrict to one root-relative path.
    #[arg(long, conflicts_with = "file_pattern")]
    file: Option<String>,
    /// Restrict to a root-relative path glob.
    #[arg(short = 'g', long)]
    file_pattern: Option<String>,
    #[arg(short = 'n', long)]
    limit: Option<usize>,
    /// Hits per file per round. A page may contain several rounds.
    #[arg(long)]
    per_file: Option<usize>,
    #[arg(short = 'C', long, default_value_t = 0)]
    context_lines: usize,
    /// Merge adjacent and overlapping snippets with --format blocks.
    #[arg(long, value_enum, default_value_t = SearchFormat::Matches)]
    format: SearchFormat,
}

impl From<Query> for SearchRequest {
    fn from(q: Query) -> Self {
        let mut request = if q.alternatives.is_empty() {
            Self::new(q.query)
        } else {
            Self::any(std::iter::once(q.query).chain(q.alternatives))
        };
        request.case_sensitive = !q.ignore_case;
        request.whole_word = q.whole_word;
        request.root = q.root_name;
        request.file = q.file;
        request.file_pattern = q.file_pattern;
        request.limit = q.limit.unwrap_or(request.limit);
        request.per_file = q.per_file;
        request.context_lines = q.context_lines;
        request.format = q.format;
        request
    }
}

fn main() -> Result<()> {
    let args = Cli::parse();
    let command = args.command.unwrap_or(Command::Serve);
    #[cfg(windows)]
    if let Command::Connect { name } = &command {
        anyhow::ensure!(
            args.project_root.is_empty()
                && args.engine_root.is_empty()
                && args.jobs.is_none()
                && !args.no_watch
                && args.extensions.is_empty()
                && args.exclude.is_empty()
                && args.exclude_dir.is_empty()
                && !args.no_default_excludes
                && args.max_file_mib == 32,
            "configure roots and indexing options on the host"
        );
        return mcp::shared::connect(name);
    }
    let mut config = Config::new(args.project_root, args.engine_root)?
        .extensions(&args.extensions)?
        .max_file_bytes(args.max_file_mib << 20)?
        .watch(!matches!(command, Command::Index | Command::Search(_)) && !args.no_watch);
    if args.no_default_excludes || !args.exclude_dir.is_empty() || !args.exclude.is_empty() {
        let mut rules = if args.no_default_excludes {
            IgnoreRules::empty()
        } else {
            IgnoreRules::default()
        };
        rules.directories.extend(args.exclude_dir);
        rules.patterns.extend(args.exclude);
        config = config.ignore_rules(rules)?;
    }
    if let Some(jobs) = args.jobs {
        config = config.jobs(jobs)?;
    }
    for root in config.roots() {
        eprintln!("codesearch: {root}");
    }
    let wait = Duration::from_secs(3600);
    match command {
        Command::Serve => mcp::serve(Arc::new(Service::start(config)?))?,
        #[cfg(windows)]
        Command::Host { name } => mcp::shared::host(config, &name)?,
        #[cfg(windows)]
        Command::Connect { .. } => unreachable!("handled before building a config"),
        Command::Index => println!(
            "{}",
            serde_json::to_string(&Service::start(config)?.wait_ready(wait)?)?
        ),
        Command::Search(query) => {
            let service = Service::start(config)?;
            service.wait_ready(wait)?;
            let mut page = service.search(query.into())?;
            // A cursor belongs to this process and cannot be reused after exit.
            page.next_cursor = None;
            println!("{}", serde_json::to_string(&page)?);
        }
    }
    Ok(())
}
