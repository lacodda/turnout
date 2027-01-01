use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

/// Point local apps at any backend stand, keep servers and secrets at hand,
/// build and deploy - from any directory.
#[derive(Parser)]
#[command(name = "turnout", version, about, propagate_version = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// Where a job's output goes: the flags every job-running command shares.
///
/// One definition flattened into `dev`, `build`, `test`, `lint`, `run` and
/// `deploy`, so the six cannot drift apart - and so clap builds these
/// arguments in a function of their own. The derive builds every subcommand's
/// arguments in one function, and in a debug build each argument keeps its
/// own slot of that function's stack frame.
#[derive(Args, Clone, Copy, Default)]
pub struct Console {
    /// Stream the output in full instead of a loader
    #[arg(short, long)]
    pub verbose: bool,
    /// Run in the background and return at once; see `turnout ps`, `logs`, `stop`
    #[arg(short, long, conflicts_with = "verbose")]
    pub detach: bool,
    /// Stay in this terminal even when TURNOUT_DETACH sends the command to the background
    #[arg(long, conflicts_with = "detach")]
    pub foreground: bool,
}

/// How a deploy goes, whatever it goes to: the flags `deploy` and `consist`
/// share, so that a group is deployed with the same switches as a target.
#[derive(Args, Clone, Copy, Default)]
pub struct DeployFlags {
    /// Skip the build step
    #[arg(short = 'n', long)]
    pub no_build: bool,
    /// Back up the remote directory before touching it
    #[arg(short, long)]
    pub backup: bool,
    /// Leave the remote directory holding the build and nothing else: every file the build does not have is removed
    #[arg(short, long)]
    pub clear: bool,
    /// Upload file by file instead of packing the artifacts into one archive
    #[arg(short = 'A', long)]
    pub no_archive: bool,
    /// Do not run the command the path asks for before writing: the stand's data is not copied
    #[arg(long)]
    pub no_before: bool,
    /// Show what the deploy would change on the server - and write nothing
    #[arg(long, conflicts_with_all = ["detach", "open"])]
    pub diff: bool,
    /// With --diff: print the comparison as JSON
    #[arg(long, requires = "diff")]
    pub json: bool,
    /// Open the stand in the browser once the deploy is through
    #[arg(short, long, conflicts_with = "detach")]
    pub open: bool,
    #[command(flatten)]
    pub console: Console,
}

/// How a command that reports prints: for a person, or for a program.
///
/// One definition flattened into every reading command, so `--json` means the
/// same everywhere and only appears where it does something.
#[derive(Args, Clone, Copy, Default)]
pub struct Format {
    /// Print JSON instead of text - the same fields, for scripts and status bars
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Initialize the data directory and walk through first-run setup
    Setup {
        /// Skip confirmation prompts and accept defaults
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
    /// Find out why something does not work: tools, ports, dotenv files, the gateway, tunnels, stands, sessions
    Doctor {
        /// Check a server instead: sshd, the sign-in, deploy directories, disk space, the restart, the web server
        #[arg(short, long, value_name = "NAME", num_args = 0..=1, conflicts_with = "fix")]
        server: Option<Option<String>>,
        /// Repair what turnout can: dotenv files, .gitignore, stale records of the gateway and tunnels - and end a process on a dev port after a yes
        #[arg(long)]
        fix: bool,
        /// With --fix: end such a process without asking
        #[arg(short = 'y', long = "yes", requires = "fix")]
        assume_yes: bool,
        #[command(flatten)]
        format: Format,
    },
    /// Show what turnout knows: apps and where they point, the gateway, jobs
    Status {
        #[command(flatten)]
        format: Format,
        /// One line for a shell prompt or a status bar: `prod · gw ok · 2 dev`
        #[arg(short, long, conflicts_with = "json")]
        short: bool,
    },
    /// Manage apps - the local projects turnout works with
    App {
        #[command(subcommand)]
        command: AppCommand,
    },
    /// Manage servers - the stands turnout routes to and deploys on
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
    /// Manage credentials - who logs in, and with a password, a key or the SSH agent
    #[command(alias = "cred")]
    Credential {
        #[command(subcommand)]
        command: CredentialCommand,
    },
    /// Manage paths - named remote directories to deploy into
    Path {
        #[command(subcommand)]
        command: PathCommand,
    },
    /// Manage targets - a named deploy route: app, server, credential and path
    Target {
        #[command(subcommand)]
        command: TargetCommand,
    },
    /// Manage the secrets credentials use, stored in the OS keyring
    Pass {
        #[command(subcommand)]
        command: PassCommand,
    },
    /// Keep the variables an app runs with on a stand - in the OS keyring, handed to `dev`, `run` and a deploy
    Env {
        #[command(subcommand)]
        command: EnvCommand,
    },
    /// Set up SSH key access to a server, and replace a key everywhere it is used
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Bind an app (or a whole group) to a server - the daily switch command
    Use {
        /// App or group name, or `-` to undo the last switch; picked interactively when omitted
        app: Option<String>,
        /// Target server, or `-` for the one it used before; picked interactively when omitted
        server: Option<String>,
        /// Switch this path of the app and what is beneath it, and nothing else; repeat for more
        #[arg(long, value_name = "PATH")]
        only: Vec<String>,
        /// Skip the stand health check
        #[arg(short = 'n', long)]
        no_check: bool,
    },
    /// Manage app groups - switch a whole contour with one `use`
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
    /// Run the local dev gateway that routes apps to their bound servers
    Gateway {
        #[command(subcommand)]
        command: GatewayCommand,
    },
    /// Hand the gateway a stand's session cookies - for stands you can only log in to in a browser
    Cookie {
        #[command(subcommand)]
        command: CookieCommand,
    },
    /// Run the app's `dev` command (app resolved from the current directory if omitted)
    Dev {
        app: Option<String>,
        #[command(flatten)]
        console: Console,
        /// Open the app's front door in the browser once the server is up
        #[arg(short, long)]
        open: bool,
        /// Add variables from a sefy record for this run: `sefy:NAME` for a record of NAME=value lines, `VAR=sefy:NAME[#FIELD]` for one value (repeatable)
        #[arg(short, long, value_name = "SOURCE")]
        with: Vec<String>,
    },
    /// Open a target's stand in the browser, or an app at http://NAME.localhost (through the gateway's front door)
    Open {
        /// Target or app name; the app of the current directory when omitted
        name: Option<String>,
    },
    /// Run the app's `build` command, or with --type the `build-TYPE` one
    Build {
        app: Option<String>,
        /// Build this type instead of the default: runs the app's `build-TYPE` command
        #[arg(short, long = "type", value_name = "TYPE")]
        r#type: Option<String>,
        #[command(flatten)]
        console: Console,
    },
    /// Run the app's `test` command
    Test {
        app: Option<String>,
        #[command(flatten)]
        console: Console,
    },
    /// Run the app's `lint` command
    Lint {
        app: Option<String>,
        #[command(flatten)]
        console: Console,
    },
    /// Run any named command from the app config
    Run {
        command: String,
        app: Option<String>,
        #[command(flatten)]
        console: Console,
        /// Open the app's front door in the browser once the command reports a server
        #[arg(short, long)]
        open: bool,
        /// Add variables from a sefy record for this run: `sefy:NAME` for a record of NAME=value lines, `VAR=sefy:NAME[#FIELD]` for one value (repeatable)
        #[arg(short, long, value_name = "SOURCE")]
        with: Vec<String>,
    },
    /// Show the jobs turnout runs: dev servers, builds, deploys and the gateway
    Ps {
        /// Keep the table on screen and refresh it every second
        #[arg(short, long, conflicts_with = "json")]
        watch: bool,
        #[command(flatten)]
        format: Format,
    },
    /// Print a job's output (the app of the current directory when omitted)
    Logs {
        /// App name, or `gateway`
        name: Option<String>,
        /// Which of the app's commands (defaults to its running job, else its latest)
        command: Option<String>,
        /// Keep printing as the job writes, until it ends
        #[arg(short, long)]
        follow: bool,
        /// Only the last N lines
        #[arg(short = 'n', long, value_name = "N")]
        lines: Option<usize>,
        /// The output of the last failure, kept even after the job ran again
        #[arg(long, conflicts_with = "follow")]
        failed: bool,
    },
    /// Start the dev servers of a whole group in the background, and wait until they answer
    Up {
        /// Group or app name; the only group when omitted, or picked interactively
        name: Option<String>,
    },
    /// Stop the dev servers of a whole group
    Down {
        /// Group or app name; the group that is up when omitted
        name: Option<String>,
    },
    /// Stop a job: every running job of an app, one command of it, or the gateway
    Stop {
        /// App name, or `gateway`
        name: Option<String>,
        /// Only this command of the app
        command: Option<String>,
    },
    /// Print variables of this process for the turnout that asked sefy for them (internal)
    #[command(name = "hand-over", hide = true)]
    HandOver {
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Run a detached job and keep its record (internal, what `--detach` spawns)
    #[command(name = "job-run", hide = true)]
    JobRun {
        #[arg(long)]
        app: String,
        #[arg(long)]
        command: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        label: String,
        /// Watch for the server to come up
        #[arg(long)]
        ready: bool,
        /// The address to report when the server names none
        #[arg(long)]
        own: Option<String>,
        /// Open the front door once the server is up
        #[arg(long)]
        open: bool,
        /// The program is turnout itself, with these arguments
        #[arg(long = "self")]
        itself: bool,
        /// Where the notification of a success leads (a deploy's stand)
        #[arg(long)]
        link: Option<String>,
        /// What `turnout up` was given, when that started it
        #[arg(long, requires = "party_run")]
        party: Option<String>,
        /// Which `turnout up` that was
        #[arg(long)]
        party_run: Option<String>,
        /// The apps it started together, this one among them
        #[arg(long)]
        party_app: Vec<String>,
        /// The command line, or turnout's arguments with `--self`
        #[arg(last = true, required = true, num_args = 1..)]
        program: Vec<String>,
    },
    /// Open an SSH session on a server - host, port, user and key from the catalogs
    Ssh {
        /// Target, server or app name; the app of the current directory when omitted
        name: Option<String>,
        /// Credential to log in with (defaults to the target's or the server's)
        #[arg(short = 'C', long)]
        credential: Option<String>,
    },
    /// Run a command on a server, in the target's deploy directory
    Exec {
        /// Target, server or app name; the app of the current directory when omitted
        name: Option<String>,
        /// Credential to log in with (defaults to the target's or the server's)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Directory to run in (defaults to the target's deploy directory)
        #[arg(short, long)]
        dir: Option<String>,
        /// The command, after `--`
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Reach a port the server reaches from a port here, over SSH, in the background: `tunnel db@staging 5432`
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Tunnel {
        #[command(subcommand)]
        command: Option<TunnelCommand>,
        /// NAME@SERVER, or SERVER alone to go by SERVER-PORT; SERVER may also be a target
        #[arg(required = true, value_name = "NAME@SERVER")]
        route: Option<String>,
        /// PORT, LOCAL:PORT or LOCAL:HOST:PORT, as `ssh -L` takes them; HOST is the server itself unless named
        #[arg(required = true, value_name = "PORTS")]
        ports: Option<String>,
        /// Credential to sign in with (defaults to the target's or the server's)
        #[arg(short = 'C', long)]
        credential: Option<String>,
    },
    /// Top up a folder on a server from a folder here: what is new or changed goes, nothing there is removed
    Copy {
        /// The folder here whose files go
        from: PathBuf,
        /// A server or a target, and the folder on it; relative to a target's deploy directory, or to where the login lands
        #[arg(value_name = "SERVER:DIR")]
        to: String,
        /// Credential to sign in with (defaults to the target's or the server's)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Show what would be sent - and send nothing
        #[arg(long)]
        diff: bool,
    },
    /// Set up deployment of an app to a server in one wizard
    #[command(name = "deploy-setup", alias = "setup-deploy")]
    DeploySetup {
        /// App name; picked interactively when omitted
        app: Option<String>,
        /// Target server; picked interactively when omitted
        #[arg(short, long)]
        server: Option<String>,
    },
    /// Deploy to a target over SSH/SFTP: build, upload, restart, check
    Deploy {
        /// Target names, APP@PROFILE for the target APP-PROFILE, or app names to use their target on the bound server; one build per app, deployed in order
        targets: Vec<String>,
        /// Deploy every app of a group to its target APP-PROFILE as one: when one fails, the others are taken back
        #[arg(short, long, value_name = "GROUP@PROFILE", conflicts_with_all = ["targets", "server", "credential", "path", "build_type"])]
        group: Option<String>,
        /// Server to use instead of the target's (without a target: instead of the app's binding)
        #[arg(short, long)]
        server: Option<String>,
        /// Credential for this run only, overriding the target's (the server's when there is no target)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Named path for this run only, overriding the target's (picked on a terminal when there is no target)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Ship this build type for this run instead of the target's: what `build-TYPE` builds, from the type's directory
        #[arg(short = 't', long, value_name = "TYPE")]
        build_type: Option<String>,
        #[command(flatten)]
        flags: DeployFlags,
    },
    /// Deploy a group to a profile as one - `deploy --group`, by its railway name
    Consist {
        /// The group and the profile: every app of GROUP goes to its target APP-PROFILE
        #[arg(value_name = "GROUP@PROFILE")]
        group: String,
        #[command(flatten)]
        flags: DeployFlags,
    },
    /// Deploy an app again whenever its build changes - in the background, until `turnout stop APP watch`
    Watch {
        /// Target name, or an app name to use its target on the bound server
        target: Option<String>,
        /// Server to use instead of the target's (without a target: instead of the app's binding)
        #[arg(short, long)]
        server: Option<String>,
        /// Credential to use instead of the target's (the server's when there is no target)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Named path to use instead of the target's (picked on a terminal when there is no target)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Watch the sources instead: build on every change, and deploy only a green build
        #[arg(short, long)]
        build: bool,
        /// Watch and ship this build type instead of the target's
        #[arg(short = 't', long, value_name = "TYPE")]
        build_type: Option<String>,
        /// Stay in this terminal instead of the background; Ctrl+C ends the watch
        #[arg(long)]
        foreground: bool,
        /// The log the background watch writes; marks the run as that watch
        #[arg(long, hide = true)]
        log: Option<PathBuf>,
    },
    /// Back up a target's deploy directory on the server; older backups beyond what the target keeps are removed
    #[command(args_conflicts_with_subcommands = true)]
    Backup {
        #[command(subcommand)]
        command: Option<BackupCommand>,
        /// Target name, or an app name to use its target on the bound server
        target: Option<String>,
        /// Server to use instead of the target's (without a target: instead of the app's binding)
        #[arg(short, long)]
        server: Option<String>,
        /// Credential for this run only, overriding the target's (the server's when there is no target)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Named path to back up, overriding the target's (picked on a terminal when there is no target)
        #[arg(short = 'p', long)]
        path: Option<String>,
    },
    /// Restore a target's deploy directory from a backup
    Restore {
        /// Target name, or an app name to use its target on the bound server
        target: Option<String>,
        /// Server to use instead of the target's (without a target: instead of the app's binding)
        #[arg(short, long)]
        server: Option<String>,
        /// Credential for this run only, overriding the target's (the server's when there is no target)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Named path to restore into, overriding the target's (picked on a terminal when there is no target)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Backup archive name (defaults to the newest); with --with-data, a copy of the data alone as well
        #[arg(short, long)]
        from: Option<String>,
        /// Put the stand's data back too, from the copy taken with the backup
        #[arg(long)]
        with_data: bool,
        /// With --with-data: do not copy the data as it is now first
        #[arg(long, requires = "with_data")]
        no_before: bool,
        /// List available backups and exit
        #[arg(short, long)]
        list: bool,
        /// With --list: print the backups as JSON
        #[arg(long, requires = "list")]
        json: bool,
    },
    /// Run a path's restart command again and check that the stand works, with nothing built or sent
    Restart {
        /// Target name, or an app name to use its target on the bound server
        target: Option<String>,
        /// Server to use instead of the target's (without a target: instead of the app's binding)
        #[arg(short, long)]
        server: Option<String>,
        /// Credential for this run only, overriding the target's (the server's when there is no target)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Named path to restart in, overriding the target's (picked on a terminal when there is no target)
        #[arg(short = 'p', long)]
        path: Option<String>,
    },
    /// Show the deploys made from this machine: when, where, which build, and how each ended
    History {
        /// Only the deploys of this target or app, or of a group by the GROUP@PROFILE it went out as
        #[arg(conflicts_with_all = ["show", "diff"])]
        name: Option<String>,
        /// How many of the newest deploys to list
        #[arg(short = 'n', long, value_name = "N", default_value_t = 20)]
        limit: usize,
        /// One deploy in full: its build, check and the restart's output
        #[arg(long, value_name = "DEPLOY", conflicts_with = "diff")]
        show: Option<String>,
        /// The commits between two deploys of one app
        #[arg(long, num_args = 2, value_names = ["FROM", "TO"])]
        diff: Option<Vec<String>>,
        #[command(flatten)]
        format: Format,
    },
    /// Put a stand, or a whole group of them, back on the build of an earlier deploy - the one before what it runs, or the one named
    Rollback {
        /// Target name, or an app name to use its target on the bound server; with --to, the deploy names it
        target: Option<String>,
        /// The deploy whose build to send again, as `turnout history` numbers it
        #[arg(long, value_name = "DEPLOY")]
        to: Option<String>,
        /// Take a group back as one: every stand its last deploy went to, or got to before it was stopped
        #[arg(long, value_name = "GROUP@PROFILE", conflicts_with_all = ["target", "to"])]
        group: Option<String>,
        /// Put the stand's data back too, from the copy taken before the build that goes
        #[arg(long)]
        with_data: bool,
        /// Do not copy the data as it is now before anything is written
        #[arg(long)]
        no_before: bool,
    },
    /// Print a shell completion script (source it from your shell profile)
    Completions {
        /// Target shell
        shell: clap_complete::Shell,
    },
    /// List entity names for shell completion (internal)
    #[command(hide = true)]
    Complete {
        /// What to list
        what: CompleteKind,
    },
    /// Write the catalogs to a file for another machine
    Export {
        /// Where to write; defaults to turnout-export.json in the current directory
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,
        /// Include stored secrets, encrypted with a passphrase you choose
        #[arg(short = 'S', long)]
        with_secrets: bool,
    },
    /// Read a file written by `turnout export`
    Import {
        /// The export file to read
        file: std::path::PathBuf,
        /// Overwrite entries that already exist instead of keeping them
        #[arg(short, long)]
        force: bool,
    },
    /// A snapshot to paste into a chat: apps and their stands, the gateway, jobs, the latest actions and requests
    Report {
        /// Put the report on the clipboard instead of printing it
        #[arg(short, long)]
        copy: bool,
        #[command(flatten)]
        format: Format,
    },
    /// Serve what turnout knows to an assistant over MCP, read-only - add it to the assistant as `turnout mcp`
    Mcp,
    /// Update turnout itself to the latest release
    SelfUpdate {
        /// Follow another channel from now on: stable, or alpha for the early builds of the next major version as well
        #[arg(short, long)]
        channel: Option<crate::update::Channel>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
        /// Replace the binary even when a package manager owns it
        #[arg(short, long)]
        force: bool,
    },
    /// Refresh the cached latest release (internal, run in the background)
    #[command(hide = true)]
    CheckUpdate,
}

#[derive(Subcommand)]
pub enum TunnelCommand {
    /// List the tunnels: where each listens, what it reaches, whether its connection is up
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Close tunnels - the ones named, or all of them
    Stop {
        /// Tunnel names; picked interactively when omitted
        names: Vec<String>,
        /// Close every tunnel
        #[arg(short, long, conflicts_with = "names")]
        all: bool,
    },
    /// Run a tunnel in the foreground (what opening one spawns)
    #[command(hide = true)]
    Run {
        #[arg(long)]
        name: String,
        #[arg(long)]
        server: String,
        #[arg(long)]
        credential: String,
        #[arg(long)]
        local_port: u16,
        #[arg(long)]
        host: String,
        #[arg(long)]
        port: u16,
        /// The log file opening a tunnel sends the output to; marks the run as detached
        #[arg(long)]
        log: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum BackupCommand {
    /// Remove all but the newest backups of a target's deploy directory
    Prune {
        /// Target name, or an app name to use its target on the bound server
        target: Option<String>,
        /// Server to use instead of the target's (without a target: instead of the app's binding)
        #[arg(short, long)]
        server: Option<String>,
        /// Credential for this run only, overriding the target's (the server's when there is no target)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// Named path whose backups to prune, overriding the target's (picked on a terminal when there is no target)
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// How many to keep (defaults to the target's --keep-backups, else 5); 0 removes them all
        #[arg(short, long, value_name = "N")]
        keep: Option<u32>,
        #[command(flatten)]
        format: Format,
    },
}

/// Entity kinds the completion helper can list.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum CompleteKind {
    Apps,
    Servers,
    Credentials,
    Paths,
    /// Named deploy targets - what `deploy` accepts
    Targets,
    Groups,
    /// Every GROUP@PROFILE whose apps all have their target - what `--group` and `consist` accept
    Consists,
    /// Every APP@PROFILE that names a target - what a command that takes a target accepts
    Profiles,
    /// Apps and groups together - what `use` accepts first
    Bindable,
    /// Targets and apps together - what `open` accepts
    Openable,
    /// Command names defined across all apps - what `run` accepts
    Commands,
    /// Build types across all apps - what `build --type` and `--build-type` accept
    Builds,
    /// Tunnels with a record - what `tunnel stop` accepts
    Tunnels,
    /// App templates, and `none` - what `--template` accepts
    Templates,
}

#[derive(Subcommand)]
pub enum GroupCommand {
    /// Create a group; without a name, the name and its apps are asked interactively
    Add {
        /// Group name (lowercase letters, digits, dashes)
        name: Option<String>,
        /// App to include (repeatable)
        #[arg(short = 'a', long = "app", value_name = "APP")]
        apps: Vec<String>,
    },
    /// List groups
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Show a group and where its apps point
    Show {
        /// Group name; picked interactively when omitted
        name: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Add or remove apps in a group
    Edit {
        /// Group name; picked interactively when omitted
        name: Option<String>,
        /// Add an app (repeatable)
        #[arg(short = 'a', long = "add-app", value_name = "APP")]
        add_apps: Vec<String>,
        /// Remove an app (repeatable)
        #[arg(short = 'r', long = "rm-app", value_name = "APP")]
        rm_apps: Vec<String>,
    },
    /// Remove a group (its apps are untouched)
    Remove {
        /// Group name; picked interactively when omitted
        name: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}

#[derive(Subcommand)]
pub enum GatewayCommand {
    /// Start the gateway in the background
    Start,
    /// Run the gateway in the foreground (what `start` spawns)
    Run {
        /// Port for the front door; picked (80, then 7000) when omitted
        #[arg(long, hide = true)]
        front_port: Option<u16>,
        /// The log file `start` sends the output to; marks the run as detached
        #[arg(long, hide = true)]
        log: Option<PathBuf>,
    },
    /// Stop the gateway - the same as `turnout stop gateway`
    Stop,
    /// Show the requests the gateway carried to the stands, or write them as a HAR file for a bug report
    Requests {
        /// Only this app's requests
        app: Option<String>,
        /// Keep printing requests as they come, until Ctrl+C
        #[arg(short, long, conflicts_with_all = ["json", "har"])]
        follow: bool,
        /// Only the latest N (default 50; with --har, every one the gateway holds)
        #[arg(short = 'n', long, value_name = "N")]
        lines: Option<usize>,
        /// Only the ones that failed: no answer, 400 and above, or an answer that broke off
        #[arg(long)]
        failed: bool,
        /// Write them to FILE as HAR - headers and bodies, secrets left out; `-` for standard output
        #[arg(long, value_name = "FILE", conflicts_with = "json")]
        har: Option<PathBuf>,
        #[command(flatten)]
        format: Format,
    },
}

#[derive(Subcommand)]
pub enum CookieCommand {
    /// Replace the app's cookies for its stand with ones copied from a browser
    ///
    /// Reads the copied text from the clipboard, or from standard input with
    /// `--stdin`: the `Cookie` request header, or a whole request copied as
    /// cURL from the browser's developer tools.
    Set {
        /// App name (defaults to the app of the current directory)
        app: Option<String>,
        /// The stand the cookies belong to (defaults to the app's current one)
        #[arg(short, long)]
        server: Option<String>,
        /// Read the copied text from standard input instead of the clipboard
        #[arg(long)]
        stdin: bool,
    },
    /// Show which apps the gateway holds cookies for, by name only
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Forget the app's cookies for its stand - the gateway is logged out there
    Clear {
        /// App name (defaults to the app of the current directory)
        app: Option<String>,
        /// The stand to forget (defaults to the app's current one)
        #[arg(short, long)]
        server: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum PassCommand {
    /// Save or replace a credential's secret in the OS keyring
    Set {
        /// Credential name; picked interactively when omitted
        credential: Option<String>,
    },
    /// Copy the secret (or the user) to the clipboard
    Copy {
        /// Credential name; picked interactively when omitted
        credential: Option<String>,
        /// Copy the user name instead of the secret
        #[arg(short, long)]
        user: bool,
        /// Print to stdout instead of copying to the clipboard
        #[arg(short, long)]
        show: bool,
    },
    /// List which credentials have a secret stored (never prints secrets)
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Remove a credential's stored secret; the credential itself stays
    Remove {
        /// Credential name; picked interactively when omitted
        credential: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}

/// Whose variables, and on which stand: what every `env` command takes.
#[derive(Args, Clone, Default)]
pub struct Stand {
    /// The app (defaults to the app of the current directory)
    #[arg(short, long)]
    pub app: Option<String>,
    /// The stand (defaults to the one the app points at)
    #[arg(short, long)]
    pub server: Option<String>,
}

#[derive(Subcommand)]
pub enum EnvCommand {
    /// Store variables for an app on a stand; a name already there gets the new value
    ///
    /// `NAME=VALUE` stores what is typed. `NAME` alone asks for the value
    /// without showing it - or reads it from standard input - so a secret
    /// stays out of the shell history. With `--from` nothing is stored: the
    /// value stays in sefy, and is taken from there each time it is needed.
    Set {
        /// NAME=VALUE, or NAME alone to be asked for the value
        #[arg(required = true, value_name = "NAME[=VALUE]")]
        variables: Vec<String>,
        /// Take the value from sefy every time instead of storing it: `sefy:RECORD[#FIELD]`
        #[arg(long, value_name = "SOURCE")]
        from: Option<String>,
        #[command(flatten)]
        stand: Stand,
    },
    /// List the variables by name - of one app, or of every app
    List {
        #[command(flatten)]
        stand: Stand,
        /// Print the variables of one app on one stand with their values, as dotenv lines
        #[arg(long, conflicts_with = "json")]
        show: bool,
        #[command(flatten)]
        format: Format,
    },
    /// Remove variables of an app on a stand
    Remove {
        /// Variable names
        #[arg(required_unless_present = "all")]
        names: Vec<String>,
        /// Remove every variable the app has on the stand
        #[arg(long, conflicts_with = "names")]
        all: bool,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
        #[command(flatten)]
        stand: Stand,
    },
    /// Store every variable of a dotenv file
    Import {
        /// The file to read (defaults to .env in the app's directory)
        file: Option<PathBuf>,
        #[command(flatten)]
        stand: Stand,
    },
}

#[derive(Subcommand)]
pub enum KeyCommand {
    /// Generate or reuse a key, authorize it on the server, and switch the
    /// credential to it
    Setup {
        /// Server name; picked interactively when omitted
        server: Option<String>,
        /// Credential to give key access (defaults to the server's)
        #[arg(short, long)]
        credential: Option<String>,
        /// Existing private key file to authorize instead of generating one
        #[arg(short = 'K', long, value_name = "PATH")]
        key: Option<String>,
    },
    /// Check that a credential's key signs in to a server
    Check {
        /// Server name; picked interactively when omitted
        server: Option<String>,
        /// Credential to check (defaults to the server's)
        #[arg(short, long)]
        credential: Option<String>,
    },
    /// Replace a credential's key on every server it signs in to; the old key is taken off them last
    Rotate {
        /// Credential name; picked interactively when omitted
        credential: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}

#[derive(Subcommand)]
pub enum CredentialCommand {
    /// Add a credential; missing details are asked interactively
    Add {
        /// Credential name (lowercase letters, digits, dashes)
        name: Option<String>,
        /// Remote user this logs in as
        #[arg(short, long)]
        user: Option<String>,
        /// How it authenticates: password, key or agent
        #[arg(short, long)]
        auth: Option<String>,
        /// Private key file (implies --auth key)
        #[arg(short = 'K', long, value_name = "PATH")]
        key: Option<String>,
    },
    /// List credentials
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Show one credential in detail (never prints secrets)
    Show {
        /// Credential name; picked interactively when omitted
        name: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Edit a credential; with no flags an interactive wizard walks the fields
    Edit {
        /// Credential name; picked interactively when omitted
        name: Option<String>,
        #[arg(short, long)]
        user: Option<String>,
        /// How it authenticates: password, key or agent
        #[arg(short, long)]
        auth: Option<String>,
        /// Private key file (empty value removes it)
        #[arg(short = 'K', long, value_name = "PATH")]
        key: Option<String>,
    },
    /// Remove a credential and its stored secret
    Remove {
        /// Credential name; picked interactively when omitted
        name: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}

#[derive(Subcommand)]
pub enum PathCommand {
    /// Add a path; missing details are asked interactively
    Add {
        /// Path name (lowercase letters, digits, dashes)
        name: Option<String>,
        /// Absolute directory on the server
        #[arg(short, long)]
        dir: Option<String>,
        /// Command to run on the server after writing here
        #[arg(short, long)]
        restart: Option<String>,
        /// Command to run there before a deploy writes, while the old build still runs; it copies the stand's data to $TURNOUT_BACKUP
        #[arg(long, value_name = "CMD")]
        before: Option<String>,
        /// Command that puts such a copy back from $TURNOUT_BACKUP, run only by --with-data
        #[arg(long, value_name = "CMD")]
        restore_data: Option<String>,
    },
    /// List paths
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Show one path in detail
    Show {
        /// Path name; picked interactively when omitted
        name: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Edit a path; with no flags an interactive wizard walks the fields
    Edit {
        /// Path name; picked interactively when omitted
        name: Option<String>,
        #[arg(short, long)]
        dir: Option<String>,
        /// Post-write command (empty value removes it)
        #[arg(short, long)]
        restart: Option<String>,
        /// Command that runs before a deploy writes, and copies the data to $TURNOUT_BACKUP (empty value removes it)
        #[arg(long, value_name = "CMD")]
        before: Option<String>,
        /// Command that puts such a copy back, run only by --with-data (empty value removes it)
        #[arg(long, value_name = "CMD")]
        restore_data: Option<String>,
    },
    /// Remove a path, and the targets that deploy into it; the directory on the server is untouched
    Remove {
        /// Path name; picked interactively when omitted
        name: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}

/// How a target proves a deploy worked: one probe, and how long to ask it.
#[derive(Args, Clone, Default)]
pub struct HealthArgs {
    /// After a deploy, GET this - a path under the target's address or a full URL; no answer below 400 rolls the deploy back. Empty clears the check
    #[arg(long, value_name = "URL", conflicts_with = "health_command")]
    pub health: Option<String>,
    /// After a deploy, run this on the server in the deploy directory; a non-zero exit rolls the deploy back. Empty clears the check
    #[arg(long, value_name = "CMD")]
    pub health_command: Option<String>,
    /// How long the health check keeps asking, in seconds (default 60)
    #[arg(long, value_name = "SECS")]
    pub health_wait: Option<u64>,
}

impl HealthArgs {
    pub fn any(&self) -> bool {
        self.health.is_some() || self.health_command.is_some() || self.health_wait.is_some()
    }
}

#[derive(Subcommand)]
pub enum TargetCommand {
    /// Add a target; missing parts are picked interactively
    Add {
        /// Target name (defaults to APP-SERVER)
        name: Option<String>,
        /// The app whose artifacts travel
        #[arg(short, long)]
        app: Option<String>,
        /// The server they land on
        #[arg(short, long)]
        server: Option<String>,
        /// The credential that logs in (defaults to the server's)
        #[arg(short = 'C', long)]
        credential: Option<String>,
        /// The named path they are written to
        #[arg(short, long)]
        path: Option<String>,
        /// Where the deployed app answers, when that is not the server's URL
        #[arg(short, long)]
        url: Option<String>,
        #[command(flatten)]
        health: HealthArgs,
        /// How many backups of its deploy directory the stand keeps (default 5)
        #[arg(long, value_name = "N")]
        keep_backups: Option<u32>,
        /// Write the app's variables for this server (`turnout env`) into this file on every deploy - relative to the deploy directory, or absolute
        #[arg(long, value_name = "FILE")]
        env_file: Option<String>,
        /// Ship this build type of the app: what its `build-TYPE` command builds (default: the `build` command)
        #[arg(short = 't', long, value_name = "TYPE")]
        build_type: Option<String>,
    },
    /// List targets
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Show one target in detail
    Show {
        /// Target name; picked interactively when omitted
        name: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Edit a target; with no flags an interactive wizard walks the fields
    Edit {
        /// Target name; picked interactively when omitted
        name: Option<String>,
        #[arg(short, long)]
        server: Option<String>,
        #[arg(short = 'C', long)]
        credential: Option<String>,
        #[arg(short, long)]
        path: Option<String>,
        /// Where the deployed app answers, when that is not the server's URL; empty clears it
        #[arg(short, long)]
        url: Option<String>,
        #[command(flatten)]
        health: HealthArgs,
        /// How many backups of its deploy directory the stand keeps (default 5)
        #[arg(long, value_name = "N")]
        keep_backups: Option<u32>,
        /// Write the app's variables for this server (`turnout env`) into this file on every deploy; empty stops writing it
        #[arg(long, value_name = "FILE")]
        env_file: Option<String>,
        /// Ship this build type of the app; empty ships the default build
        #[arg(short = 't', long, value_name = "TYPE")]
        build_type: Option<String>,
    },
    /// Rename a target
    Rename {
        /// Target name; picked interactively when omitted
        name: Option<String>,
        /// The new name
        to: Option<String>,
    },
    /// Remove a target (the entities it names are untouched)
    Remove {
        /// Target name; picked interactively when omitted
        name: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}

#[derive(Subcommand)]
pub enum AppCommand {
    /// Add an app: as its project's turnout.json describes it, or from flags and an interactive form
    Add {
        /// App name (lowercase letters, digits, dashes); a project's turnout.json names it
        name: Option<String>,
        /// Project directory (default: the current one, when it holds a turnout.json and no name is given)
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Pin the app's gateway port (default: searched from 7100 on when the app is added)
        #[arg(short = 'P', long)]
        port: Option<u16>,
        /// Environment variable that carries the gateway URL to the app's commands (default: TURNOUT_GATEWAY_URL)
        #[arg(short = 'e', long = "env-var", value_name = "NAME")]
        env_var: Option<String>,
        /// Dotenv file turnout keeps in step with the port, relative to the project (default: .env.development.local)
        #[arg(long = "env-file", value_name = "FILE")]
        env_file: Option<String>,
        /// Port the dev server listens on (default: searched from 5100 on at the first `dev`)
        #[arg(long = "dev-port", value_name = "PORT")]
        dev_port: Option<u16>,
        /// Build artifact directory, relative to the project path; TYPE=DIR for a build type's own (repeatable)
        #[arg(short, long, value_name = "DIR")]
        dist: Vec<String>,
        /// Set a command as NAME=CMD (repeatable); overrides detected defaults
        #[arg(short = 'c', long = "command", value_name = "NAME=CMD")]
        commands: Vec<String>,
        /// Allow a server for this app (repeatable)
        #[arg(short = 's', long = "server", value_name = "SERVER")]
        servers: Vec<String>,
        /// Start from a template: its name, a template file's path, or `none` (default: the one the project matches - see `app templates`)
        #[arg(short = 't', long, value_name = "NAME")]
        template: Option<String>,
    },
    /// List the app templates, or print one
    Templates {
        /// Template name; prints the template as its file would be, a starting point for one's own
        name: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// List apps
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Show one app in detail
    Show {
        /// App name; picked interactively when omitted
        name: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Edit an app; with no flags an interactive wizard walks the fields
    Edit {
        /// App name; picked interactively when omitted
        name: Option<String>,
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// The app's gateway port; 0 leaves the app without one
        #[arg(short = 'P', long)]
        port: Option<u16>,
        /// Environment variable that carries the gateway URL to the app's commands
        #[arg(short = 'e', long = "env-var", value_name = "NAME")]
        env_var: Option<String>,
        /// Dotenv file turnout keeps in step with the port, relative to the project
        #[arg(long = "env-file", value_name = "FILE")]
        env_file: Option<String>,
        /// Port the dev server listens on; 0 lets the next `dev` assign one
        #[arg(long = "dev-port", value_name = "PORT")]
        dev_port: Option<u16>,
        /// Build artifact directory, relative to the project path; TYPE=DIR for a build type's own, TYPE= to remove that (repeatable)
        #[arg(short, long, value_name = "DIR")]
        dist: Vec<String>,
        /// Set a command as NAME=CMD, or NAME= to remove it (repeatable)
        #[arg(short = 'c', long = "command", value_name = "NAME=CMD")]
        commands: Vec<String>,
        /// Allow a server (repeatable)
        #[arg(short = 'a', long = "add-server", value_name = "SERVER")]
        add_servers: Vec<String>,
        /// Disallow a server (repeatable); emptying the allow-list this way is refused - see --any-server
        #[arg(short = 'r', long = "rm-server", value_name = "SERVER")]
        rm_servers: Vec<String>,
        /// Lift the allow-list: the app may use any server
        #[arg(long, conflicts_with_all = ["add_servers", "rm_servers"])]
        any_server: bool,
        /// Apply a template over the app: its name or a template file's path; the other flags still have the last word
        #[arg(short = 't', long, value_name = "NAME")]
        template: Option<String>,
    },
    /// Remove an app from the catalog (the project on disk is not touched)
    Remove {
        /// App name; picked interactively when omitted
        name: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}

#[derive(Subcommand)]
pub enum ServerCommand {
    /// Add a server; missing details are asked interactively
    Add {
        /// Server name (lowercase letters, digits, dashes)
        name: Option<String>,
        /// Base URL, e.g. https://staging.example.com
        #[arg(short, long)]
        url: Option<String>,
        /// Human-friendly label
        #[arg(short, long)]
        label: Option<String>,
        /// SSH host and port when they differ from the URL's host
        #[arg(short = 'H', long, value_name = "HOST[:PORT]")]
        host: Option<String>,
        /// Credential used to log in here
        #[arg(short, long)]
        credential: Option<String>,
        /// Accept self-signed or invalid TLS certificates for this server
        #[arg(short, long)]
        insecure: bool,
    },
    /// List servers
    List {
        #[command(flatten)]
        format: Format,
    },
    /// Show one server in detail
    Show {
        /// Server name; picked interactively when omitted
        name: Option<String>,
        #[command(flatten)]
        format: Format,
    },
    /// Edit a server; with no flags an interactive wizard walks the fields
    Edit {
        /// Server name; picked interactively when omitted
        name: Option<String>,
        #[arg(short, long)]
        url: Option<String>,
        #[arg(short, long)]
        label: Option<String>,
        /// SSH host and port (empty value falls back to the URL's host)
        #[arg(short = 'H', long, value_name = "HOST[:PORT]")]
        host: Option<String>,
        /// Credential used to log in here (empty value unsets it)
        #[arg(short, long)]
        credential: Option<String>,
        /// Accept invalid TLS certificates for this server
        #[arg(short, long, conflicts_with = "secure")]
        insecure: bool,
        /// Require valid TLS certificates for this server
        #[arg(short = 'S', long)]
        secure: bool,
    },
    /// Remove a server from the catalog, with its targets; apps that allowed it are updated
    Remove {
        /// Server name; picked interactively when omitted
        name: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
        /// Remove it even when it is the only server an app may use - that app may then use any server
        #[arg(short, long)]
        force: bool,
    },
    /// Trust the host key the server presents now - after it was reinstalled, or to check it before the first connection
    Trust {
        /// Server name; picked interactively when omitted
        name: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        assume_yes: bool,
    },
}
