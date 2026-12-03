//! Headless CLI for the same shell features as `window.shell`.
//!
//! `app-ly ai "say hi"` runs the command and exits — no window. With no
//! recognised command the desktop app starts as usual.

use crate::agent::mcp_service::AppLyMcpService;
use crate::ai::{AiOptions, AiSettings, AiState, ToolDispatch, ToolSpec};
use crate::commands::{self, ShellState};
use crate::config::{
    discover_config_headless, load_settings, missing_config_message, CommandEntry, DiscoverError,
    ShellConfig,
};
use crate::db::{self, DbState};
use crate::paths::resolve_paths;
use crate::process::ProcessState;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const USAGE: &str = "\
Usage: app-ly [--config PATH] [--json] <command> [args]

Headless access to the same shell as window.shell. No window is opened.
With no command, the desktop app launches as usual.

Commands:
  info                         Loaded app.toml, paths, AI availability
  ai <prompt>                  On-device generate; --tool NAME exposes a command
  db query <db> <sql>          SELECT → JSON
  db exec  <db> <sql>          INSERT/UPDATE/DELETE → JSON
  file read <name>
  file write <name> [text]     Text from args, or stdin if omitted
  file delete <name>
  fetch <url>
  run [name] [args...]         Allowlisted program from this app.toml (no name → list)
  agent                       Agent CLI gateway (MCP tools/resources)
  help

Options:
  --config PATH                Same as the GUI flag
  --json                       Machine-readable output where it applies
  --mcp-server [PORT]         Start MCP server only (no GUI), port defaults to 3000
  --mcp-token TOKEN           Authentication token for MCP server (visible in ps;
                              prefer the APP_LY_MCP_TOKEN environment variable)

ai options:
  --tool NAME                  Expose the [[allowedCommands]] entry NAME as a tool
                               (repeatable; none by default)
  --stream                     Write tokens as they arrive
  --instructions TEXT
  --temperature N
  --max-tokens N
  --schema JSON                Structured output (generateObject)

agent subcommands:
  app-ly agent list-tools      List all available MCP tools
  app-ly agent list-resources  List all available MCP resources
  app-ly agent call-tool <name> [args]  Call a tool with JSON args
  app-ly agent read-resource <uri>      Read a resource

db / fetch options:
  --params JSON                Bind parameters as a JSON array (db)
  --method GET|POST|...
  --body TEXT

Examples:
  app-ly.app/Contents/MacOS/app-ly ai \"say hi\"
  app-ly --config ./app.toml db query notes.db \"select * from notes\"
  app-ly run git status
";

#[derive(Debug, PartialEq)]
enum Invocation {
    Gui,
    Cli(Cli),
    McpServer {
        config: Option<PathBuf>,
        port: u16,
        token: Option<String>,
    },
}

#[derive(Debug, PartialEq)]
struct Cli {
    config: Option<PathBuf>,
    json: bool,
    command: Command,
}

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    Info,
    Ai {
        prompt: String,
        stream: bool,
        instructions: Option<String>,
        temperature: Option<f64>,
        max_tokens: Option<u32>,
        schema: Option<String>,
        /// `--tool NAME`: the `[[allowedCommands]]` entries exposed as tools.
        tools: Vec<String>,
    },
    DbQuery {
        db: String,
        sql: String,
        params: Option<String>,
    },
    DbExec {
        db: String,
        sql: String,
        params: Option<String>,
    },
    FileRead {
        name: String,
    },
    FileWrite {
        name: String,
        contents: Option<String>,
    },
    FileDelete {
        name: String,
    },
    Fetch {
        url: String,
        method: Option<String>,
        body: Option<String>,
    },
    Run {
        name: Option<String>,
        args: Vec<String>,
    },
    AgentListTools,
    AgentListResources,
    AgentCallTool {
        name: String,
        args: Option<String>,
    },
    AgentReadResource {
        uri: String,
    },
}

fn is_cli_command(name: &str) -> bool {
    matches!(
        name,
        "ai" | "db" | "file" | "fetch" | "run" | "info" | "agent" | "help" | "-h" | "--help"
    )
}

fn parse<I, S>(args: I) -> Result<Invocation, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|s| s.as_ref().to_string())
        .filter(|s| !s.starts_with("-psn_"))
        .collect();

    let mut config = None;
    let mut json = false;
    let mut mcp_server_port = None;
    let mut mcp_server_token = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                let path = args
                    .get(i + 1)
                    .ok_or_else(|| "--config requires a path".to_string())?;
                config = Some(PathBuf::from(path));
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            "--mcp-server" => {
                // Check if there's a port number
                if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                    mcp_server_port =
                        Some(args[i + 1].parse::<u16>().map_err(|_| {
                            "--mcp-server requires a valid port number".to_string()
                        })?);
                    i += 2;
                } else {
                    mcp_server_port = Some(3000); // Default port
                    i += 1;
                }
            }
            "--mcp-token" => {
                let token = args
                    .get(i + 1)
                    .ok_or_else(|| "--mcp-token requires a value".to_string())?;
                mcp_server_token = Some(token.clone());
                i += 2;
            }
            "--help" | "-h" => {
                return Ok(Invocation::Cli(Cli {
                    config,
                    json,
                    command: Command::Help,
                }));
            }
            flag if flag.starts_with('-') => {
                // OS / Tauri may pass unknown flags; without a command, launch GUI.
                return Ok(Invocation::Gui);
            }
            _ => break,
        }
    }

    if i >= args.len() {
        // Check if we have MCP server flags without a command
        if mcp_server_port.is_some() {
            return Ok(Invocation::McpServer {
                config,
                port: mcp_server_port.unwrap_or(3000),
                token: mcp_server_token,
            });
        }
        return Ok(Invocation::Gui);
    }

    if !is_cli_command(&args[i]) {
        // Check if we have MCP server flags
        if mcp_server_port.is_some() {
            return Ok(Invocation::McpServer {
                config,
                port: mcp_server_port.unwrap_or(3000),
                token: mcp_server_token,
            });
        }
        return Ok(Invocation::Gui);
    }

    parse_command(&args[i..], config, json)
}

fn take_flag_value(
    rest: &[String],
    index: &mut usize,
    flag: &str,
) -> Result<Option<String>, String> {
    if rest.get(*index).map(String::as_str) != Some(flag) {
        return Ok(None);
    }
    let value = rest
        .get(*index + 1)
        .ok_or_else(|| format!("{flag} requires a value"))?;
    *index += 2;
    Ok(Some(value.clone()))
}

fn parse_command(
    args: &[String],
    mut config: Option<PathBuf>,
    mut json: bool,
) -> Result<Invocation, String> {
    let cmd = args[0].as_str();
    let rest = &args[1..];

    let cli = |command| {
        Invocation::Cli(Cli {
            config: config.clone(),
            json,
            command,
        })
    };

    match cmd {
        "help" | "-h" | "--help" => Ok(cli(Command::Help)),
        "info" => {
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    "--config" => {
                        config = Some(PathBuf::from(
                            rest.get(i + 1)
                                .ok_or_else(|| "--config requires a path".to_string())?,
                        ));
                        i += 2;
                    }
                    other => return Err(format!("unexpected argument: {other}")),
                }
            }
            Ok(Invocation::Cli(Cli {
                config,
                json,
                command: Command::Info,
            }))
        }
        "ai" => parse_ai(rest, config, json),
        "db" => parse_db(rest, config, json),
        "file" => parse_file(rest, config, json),
        "fetch" => parse_fetch(rest, config, json),
        "run" => {
            let name = rest.first().cloned();
            let args = if rest.is_empty() {
                Vec::new()
            } else {
                rest[1..].to_vec()
            };
            Ok(cli(Command::Run { name, args }))
        }
        "agent" => parse_agent(rest, config, json),
        other => Err(format!("unknown command: {other}")),
    }
}

fn parse_ai(
    rest: &[String],
    mut config: Option<PathBuf>,
    mut json: bool,
) -> Result<Invocation, String> {
    let mut stream = false;
    let mut instructions = None;
    let mut temperature = None;
    let mut max_tokens = None;
    let mut schema = None;
    let mut tools = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--tool" => {
                let name = take_flag_value(rest, &mut i, "--tool")?
                    .ok_or_else(|| "--tool requires a command name".to_string())?;
                if !tools.contains(&name) {
                    tools.push(name);
                }
            }
            "--stream" => {
                stream = true;
                i += 1;
            }
            "--config" => {
                config = Some(PathBuf::from(
                    rest.get(i + 1)
                        .ok_or_else(|| "--config requires a path".to_string())?,
                ));
                i += 2;
            }
            "--instructions" => {
                instructions = take_flag_value(rest, &mut i, "--instructions")?;
            }
            "--temperature" => {
                let raw = take_flag_value(rest, &mut i, "--temperature")?
                    .ok_or_else(|| "--temperature requires a value".to_string())?;
                temperature = Some(
                    raw.parse::<f64>()
                        .map_err(|_| format!("invalid --temperature: {raw}"))?,
                );
            }
            "--max-tokens" => {
                let raw = take_flag_value(rest, &mut i, "--max-tokens")?
                    .ok_or_else(|| "--max-tokens requires a value".to_string())?;
                max_tokens = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("invalid --max-tokens: {raw}"))?,
                );
            }
            "--schema" => {
                schema = take_flag_value(rest, &mut i, "--schema")?;
            }
            "--" => {
                i += 1;
                break;
            }
            flag if flag.starts_with('-') && flag != "-" => {
                return Err(format!("unknown ai flag: {flag}"));
            }
            _ => break,
        }
    }

    if stream && json {
        return Err("--stream and --json cannot be used together".into());
    }
    if stream && schema.is_some() {
        return Err("--stream cannot be used with --schema".into());
    }

    let prompt = rest[i..].join(" ");
    Ok(Invocation::Cli(Cli {
        config,
        json,
        command: Command::Ai {
            prompt,
            stream,
            instructions,
            temperature,
            max_tokens,
            schema,
            tools,
        },
    }))
}

fn parse_db(
    rest: &[String],
    mut config: Option<PathBuf>,
    json: bool,
) -> Result<Invocation, String> {
    let action = rest
        .first()
        .map(String::as_str)
        .ok_or_else(|| "db requires `query` or `exec`".to_string())?;
    if action != "query" && action != "exec" {
        return Err(format!(
            "unknown db action: {action} (expected query or exec)"
        ));
    }

    let mut params = None;
    let mut positional = Vec::new();
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--params" => {
                params = take_flag_value(rest, &mut i, "--params")?;
            }
            "--config" => {
                config = Some(PathBuf::from(
                    rest.get(i + 1)
                        .ok_or_else(|| "--config requires a path".to_string())?,
                ));
                i += 2;
            }
            "--" => {
                positional.extend_from_slice(&rest[i + 1..]);
                break;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown db flag: {flag}"));
            }
            _ => {
                positional.push(rest[i].clone());
                i += 1;
            }
        }
    }

    let db = positional
        .first()
        .cloned()
        .ok_or_else(|| "db requires a database file name".to_string())?;
    let sql = positional[1..].join(" ");
    if sql.is_empty() {
        return Err("db requires an SQL statement".into());
    }

    let command = if action == "query" {
        Command::DbQuery { db, sql, params }
    } else {
        Command::DbExec { db, sql, params }
    };
    Ok(Invocation::Cli(Cli {
        config,
        json,
        command,
    }))
}

fn parse_file(rest: &[String], config: Option<PathBuf>, json: bool) -> Result<Invocation, String> {
    let action = rest
        .first()
        .map(String::as_str)
        .ok_or_else(|| "file requires `read`, `write`, or `delete`".to_string())?;
    let name = rest
        .get(1)
        .cloned()
        .ok_or_else(|| format!("file {action} requires a file name"))?;
    let command = match action {
        "read" => Command::FileRead { name },
        "delete" => Command::FileDelete { name },
        "write" => {
            let extra = &rest[2..];
            let contents = if extra.is_empty() {
                None
            } else {
                Some(extra.join(" "))
            };
            Command::FileWrite { name, contents }
        }
        other => return Err(format!("unknown file action: {other}")),
    };
    Ok(Invocation::Cli(Cli {
        config,
        json,
        command,
    }))
}

fn parse_fetch(
    rest: &[String],
    mut config: Option<PathBuf>,
    json: bool,
) -> Result<Invocation, String> {
    let mut method = None;
    let mut body = None;
    let mut url = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--method" => {
                method = take_flag_value(rest, &mut i, "--method")?;
            }
            "--body" => {
                body = take_flag_value(rest, &mut i, "--body")?;
            }
            "--config" => {
                config = Some(PathBuf::from(
                    rest.get(i + 1)
                        .ok_or_else(|| "--config requires a path".to_string())?,
                ));
                i += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown fetch flag: {flag}"));
            }
            _ => {
                if url.is_some() {
                    return Err("fetch takes a single URL".into());
                }
                url = Some(rest[i].clone());
                i += 1;
            }
        }
    }
    let url = url.ok_or_else(|| "fetch requires a URL".to_string())?;
    Ok(Invocation::Cli(Cli {
        config,
        json,
        command: Command::Fetch { url, method, body },
    }))
}

fn parse_agent(rest: &[String], config: Option<PathBuf>, json: bool) -> Result<Invocation, String> {
    let action = rest.first().map(String::as_str).ok_or_else(|| {
        "agent requires a subcommand (list-tools, list-resources, call-tool, read-resource)"
            .to_string()
    })?;

    match action {
        "list-tools" => Ok(Invocation::Cli(Cli {
            config,
            json,
            command: Command::AgentListTools,
        })),
        "list-resources" => Ok(Invocation::Cli(Cli {
            config,
            json,
            command: Command::AgentListResources,
        })),
        "call-tool" => {
            let name = rest
                .get(1)
                .cloned()
                .ok_or_else(|| "agent call-tool requires a tool name".to_string())?;
            let args = if rest.len() > 2 {
                Some(rest[2..].join(" "))
            } else {
                None
            };
            Ok(Invocation::Cli(Cli {
                config,
                json,
                command: Command::AgentCallTool { name, args },
            }))
        }
        "read-resource" => {
            let uri = rest
                .get(1)
                .cloned()
                .ok_or_else(|| "agent read-resource requires a URI".to_string())?;
            Ok(Invocation::Cli(Cli {
                config,
                json,
                command: Command::AgentReadResource { uri },
            }))
        }
        other => Err(format!("unknown agent subcommand: {other} (expected list-tools, list-resources, call-tool, read-resource)")),
    }
}

fn read_stdin() -> Result<String, String> {
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| format!("read stdin: {e}"))?;
    Ok(buf)
}

fn parse_params(raw: Option<&str>) -> Result<Option<Vec<Value>>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("--params must be a JSON array: {e}"))?;
    match value {
        Value::Array(items) => Ok(Some(items)),
        _ => Err("--params must be a JSON array".into()),
    }
}

struct AppCtx {
    config: ShellConfig,
    config_dir: PathBuf,
    config_path: PathBuf,
    data_root: PathBuf,
    contents_dir: PathBuf,
}

fn load_ctx(config_override: Option<&Path>) -> Result<AppCtx, String> {
    let discovery = match discover_config_headless(config_override) {
        Ok(discovery) => discovery,
        Err(DiscoverError::Missing(searched)) => {
            return Err(missing_config_message(&searched));
        }
        Err(DiscoverError::Failed(message)) => return Err(message),
    };
    let resolved = resolve_paths(&discovery.config, &discovery.config_dir)?;
    Ok(AppCtx {
        config: discovery.config,
        config_dir: discovery.config_dir,
        config_path: discovery.config_path,
        data_root: resolved.data_root,
        contents_dir: resolved.contents_dir,
    })
}

fn print_json(value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| format!("encode json: {e}"))?;
    println!("{text}");
    Ok(())
}

/// The `[agent]` table as `info` shows it: harness names only. Harness
/// `env` (API keys), executables and every token (`[mcp] token`,
/// `[webdriver] token`) are never printed.
fn agent_summary(config: &ShellConfig) -> Value {
    match &config.agent {
        Some(agent) if agent.enabled.unwrap_or(true) => json!({
            "enabled": true,
            "harnesses": agent.harnesses.clone().unwrap_or_default()
                .iter().map(|h| h.name.clone()).collect::<Vec<_>>(),
        }),
        Some(_) => json!({ "enabled": false }),
        None => Value::Null,
    }
}

/// `info --json`: names and paths, no secrets (see `agent_summary`).
fn info_json(ctx: &AppCtx, settings: &HashMap<String, String>, ai: &Value) -> Value {
    let commands: Vec<&str> = ctx
        .config
        .allowed_commands
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    json!({
        "name": ctx.config.name,
        "config": ctx.config_path,
        "configDir": ctx.config_dir,
        "contentsDir": ctx.contents_dir,
        "dataPath": ctx.data_root,
        "settings": settings,
        "allowedCommands": commands,
        "ai": ai,
        "agent": agent_summary(&ctx.config),
    })
}

fn cmd_info(ctx: &AppCtx, json: bool) -> Result<(), String> {
    let settings = load_settings(&ctx.config, &ctx.config_dir);
    let ai = AiState::new(AiSettings::from_config(ctx.config.ai.as_ref()));
    let info = ai.info();
    let commands: Vec<String> = ctx
        .config
        .allowed_commands
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    let agent = agent_summary(&ctx.config);

    if json {
        let ai = serde_json::to_value(&info).map_err(|e| format!("encode ai info: {e}"))?;
        return print_json(&info_json(ctx, &settings, &ai));
    }

    println!("name            {}", ctx.config.name);
    println!("config          {}", ctx.config_path.display());
    println!("configDir       {}", ctx.config_dir.display());
    println!("contentsDir     {}", ctx.contents_dir.display());
    println!("dataPath        {}", ctx.data_root.display());
    if commands.is_empty() {
        println!("allowedCommands  (none)");
    } else {
        println!("allowedCommands  {}", commands.join(", "));
    }
    match agent {
        Value::Null => println!("agent           (no [agent] table)"),
        enabled if enabled["enabled"].as_bool() == Some(true) => {
            let harnesses: Vec<String> = enabled["harnesses"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            if harnesses.is_empty() {
                println!("agent           enabled — harnesses (none configured)");
            } else {
                println!(
                    "agent           enabled — harnesses {}",
                    harnesses.join(", ")
                );
            }
        }
        _ => println!("agent           disabled"),
    }
    match (info.available, info.reason, info.detail) {
        (true, _, _) => {
            let label = info
                .models
                .first()
                .map(|model| model.name.as_str())
                .unwrap_or("On-device model");
            println!("ai              available ({label})");
        }
        (false, Some(reason), Some(detail)) => {
            println!("ai              unavailable ({reason}) — {detail}");
        }
        (false, Some(reason), None) => {
            println!("ai              unavailable ({reason})");
        }
        (false, None, _) => println!("ai              unavailable"),
    }
    Ok(())
}

fn command_tools(commands: &[CommandEntry]) -> Vec<ToolSpec> {
    commands
        .iter()
        .map(|entry| ToolSpec {
            name: entry.name.clone(),
            description: format!(
                "Run the allowlisted program `{}` (app.toml name \"{}\"). Pass only arguments the allowlist accepts.",
                entry.program, entry.name
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Arguments to pass to the program"
                    }
                },
                "required": ["args"],
            }),
        })
        .collect()
}

fn tool_args(arguments: &Value) -> Result<Vec<String>, String> {
    let as_strings = |items: &[Value]| -> Result<Vec<String>, String> {
        items
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "args must be an array of strings".to_string())
            })
            .collect()
    };
    match arguments {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => as_strings(items),
        Value::Object(map) => match map.get("args") {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => as_strings(items),
            Some(Value::String(text)) => Ok(vec![text.clone()]),
            Some(_) => Err("args must be an array of strings".into()),
        },
        Value::String(text) => Ok(vec![text.clone()]),
        _ => Err("tool arguments must be an object with args[]".into()),
    }
}

/// Most tool calls one `app-ly ai` run may make; later calls get an error.
const MAX_AI_TOOL_CALLS: usize = 16;

fn command_dispatch(processes: Arc<ProcessState>) -> ToolDispatch {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Arc::new(move |name: &str, arguments: Value| {
        let made = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if made >= MAX_AI_TOOL_CALLS {
            return json!({
                "error": format!("tool call limit reached ({MAX_AI_TOOL_CALLS} per run); answer without more tool calls")
            });
        }
        let args = match tool_args(&arguments) {
            Ok(args) => args,
            Err(error) => return json!({ "error": error }),
        };
        match processes.run_sync(name, args, None, None) {
            Ok(result) => json!({
                "stdout": result.stdout,
                "stderr": result.stderr,
                "code": result.code,
                "timedOut": result.timed_out,
            }),
            Err(error) => json!({ "error": error }),
        }
    })
}

/// Whether an entry accepts any arguments (no `args` and no `extraArgs`).
fn has_unrestricted_args(entry: &CommandEntry) -> bool {
    entry.args.is_none() && entry.extra_args.is_none()
}

/// The `[[allowedCommands]]` entries named by `--tool`, in order. Unknown
/// names are an error. Nothing is exposed unless named: a prompt carrying
/// untrusted text (`curl … | app-ly ai -`) could otherwise run any
/// allowlisted program. An entry with unrestricted arguments is exposed
/// only because `--tool` named it, and `warn` hears about it.
fn selected_tools(
    commands: &[CommandEntry],
    names: &[String],
    mut warn: impl FnMut(String),
) -> Result<Vec<CommandEntry>, String> {
    names
        .iter()
        .map(|name| {
            let entry = commands
                .iter()
                .find(|entry| &entry.name == name)
                .ok_or_else(|| {
                    let known: Vec<&str> = commands.iter().map(|e| e.name.as_str()).collect();
                    if known.is_empty() {
                        format!("--tool {name}: this app.toml has no [[allowedCommands]]")
                    } else {
                        format!(
                            "--tool {name}: no such [[allowedCommands]] entry (allowed: {})",
                            known.join(", ")
                        )
                    }
                })?;
            if has_unrestricted_args(entry) {
                warn(format!(
                    "warning: --tool {name} has unrestricted arguments (no args/extraArgs in app.toml); the model may pass it anything"
                ));
            }
            Ok(entry.clone())
        })
        .collect()
}

fn cli_ai_bridge(
    ctx: &AppCtx,
    names: &[String],
) -> Result<(Vec<ToolSpec>, Option<ToolDispatch>), String> {
    let entries = selected_tools(&ctx.config.allowed_commands, names, |line| {
        eprintln!("{line}")
    })?;
    if entries.is_empty() {
        return Ok((Vec::new(), None));
    }
    // The process state holds the selected entries only, so a model that
    // names another command gets "no allowed command" back.
    let processes = Arc::new(ProcessState::new(entries.clone(), ctx.config_dir.clone()));
    Ok((command_tools(&entries), Some(command_dispatch(processes))))
}

#[allow(clippy::too_many_arguments)] // one flag per CLI argument, mirroring `app-ly ai --help`
fn cmd_ai(
    ctx: &AppCtx,
    prompt: String,
    stream: bool,
    instructions: Option<String>,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    schema: Option<String>,
    tool_names: Vec<String>,
    json: bool,
) -> Result<(), String> {
    let prompt = if prompt.is_empty() || prompt == "-" {
        let text = read_stdin()?;
        if text.trim().is_empty() {
            return Err("ai requires a prompt (argument or stdin)".into());
        }
        text
    } else {
        prompt
    };

    let ai = AiState::new(AiSettings::from_config(ctx.config.ai.as_ref()));
    let (tools, dispatch) = cli_ai_bridge(ctx, &tool_names)?;
    let options = AiOptions {
        instructions,
        temperature,
        max_tokens,
        tools,
        ..AiOptions::default()
    };

    if let Some(schema) = schema {
        let schema: Value =
            serde_json::from_str(&schema).map_err(|e| format!("--schema must be JSON: {e}"))?;
        let result = ai.generate_object_sync(prompt, schema, options, dispatch)?;
        if json {
            return print_json(&json!({
                "object": result.object,
                "model": result.model,
                "toolCalls": result.tool_calls,
            }));
        }
        let text = serde_json::to_string_pretty(&result.object)
            .map_err(|e| format!("encode object: {e}"))?;
        println!("{text}");
        return Ok(());
    }

    if stream {
        let mut stdout = io::stdout();
        let result = ai.stream_sync(
            prompt,
            options,
            Box::new(move |delta: &str| {
                let _ = write!(stdout, "{delta}");
                let _ = stdout.flush();
            }),
            dispatch,
        )?;
        if !result.text.ends_with('\n') {
            println!();
        }
        return Ok(());
    }

    let result = ai.generate_sync(prompt, options, dispatch)?;
    if json {
        return print_json(&json!({
            "text": result.text,
            "model": result.model,
            "toolCalls": result.tool_calls,
        }));
    }
    println!("{}", result.text);
    Ok(())
}

fn cmd_db(
    ctx: &AppCtx,
    exec: bool,
    db_name: String,
    sql: String,
    params: Option<String>,
) -> Result<(), String> {
    let shell = ShellState {
        data_root: ctx.data_root.clone(),
    };
    let db = DbState::new();
    let params = parse_params(params.as_deref())?;
    let outcome = if exec {
        let result = db::db_execute(&shell, &db, db_name.clone(), sql, params)?;
        json!({
            "changes": result.changes,
            "lastInsertRowid": result.last_insert_rowid,
        })
    } else {
        let result = db::db_query(&shell, &db, db_name.clone(), sql, params)?;
        json!({
            "columns": result.columns,
            "rows": result.rows,
        })
    };
    let _ = db::db_close(&db, Some(&db_name));
    print_json(&outcome)
}

fn cmd_file(ctx: &AppCtx, command: &Command, json: bool) -> Result<(), String> {
    let shell = ShellState {
        data_root: ctx.data_root.clone(),
    };
    match command {
        Command::FileRead { name } => {
            let contents = commands::read_file(&shell, name)?;
            if json {
                return print_json(&json!({ "name": name, "contents": contents }));
            }
            print!("{contents}");
            if !contents.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        Command::FileWrite { name, contents } => {
            let text = match contents {
                Some(text) => text.clone(),
                None => read_stdin()?,
            };
            commands::save_file(&shell, name, &text)?;
            if json {
                return print_json(&json!({ "ok": true, "name": name }));
            }
            Ok(())
        }
        Command::FileDelete { name } => {
            commands::delete_file(&shell, name)?;
            if json {
                return print_json(&json!({ "ok": true, "name": name }));
            }
            Ok(())
        }
        _ => unreachable!("cmd_file called with non-file command"),
    }
}

fn cmd_fetch(
    url: String,
    method: Option<String>,
    body: Option<String>,
    json: bool,
) -> Result<(), String> {
    let response = commands::fetch_blocking(url, method, None, body)?;
    if json {
        print_json(&json!({
            "ok": response.ok,
            "status": response.status,
            "statusText": response.status_text,
            "headers": response.headers,
            "body": response.body,
        }))?;
    } else {
        print!("{}", response.body);
        if !response.body.ends_with('\n') {
            println!();
        }
    }
    if response.ok {
        Ok(())
    } else {
        Err(format!("HTTP {}", response.status))
    }
}

/// The CLI gateway's validator: the deny-most default (no commands, no page,
/// fetch or clipboard tools, files in the data root), narrowed further by
/// `[mcp.security]` so it is never more permissive than the config.
fn gateway_security(ctx: &AppCtx) -> crate::agent::security::SecurityValidator {
    let config = ctx.config.mcp.as_ref().and_then(|m| m.security.clone());
    crate::agent::security::default_security_validator(ctx.data_root.clone()).narrowed_by(&config)
}

fn cmd_agent_list_tools(ctx: &AppCtx, json: bool) -> Result<(), String> {
    use crate::agent::mcp::McpService;

    let security = gateway_security(ctx);
    let service = AppLyMcpService::new(
        security,
        ctx.data_root.clone(),
        ctx.contents_dir.clone(),
        ctx.config.allowed_commands.clone(),
    );
    let tools = service.tools();

    if json {
        let tools_json: Vec<_> = tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "inputSchema": tool.input_schema,
                })
            })
            .collect();
        print_json(&json!(tools_json))?;
    } else {
        println!("Available MCP tools:");
        for tool in tools {
            println!(
                "  {} - {}",
                tool.name,
                tool.description.as_deref().unwrap_or("")
            );
        }
    }
    Ok(())
}

fn cmd_agent_list_resources(ctx: &AppCtx, json: bool) -> Result<(), String> {
    use crate::agent::mcp::McpService;

    let security = gateway_security(ctx);
    let service = AppLyMcpService::new(
        security,
        ctx.data_root.clone(),
        ctx.contents_dir.clone(),
        ctx.config.allowed_commands.clone(),
    );
    let resources = service.resources();

    if json {
        let resources_json: Vec<_> = resources
            .iter()
            .map(|resource| {
                json!({
                    "uri": resource.uri,
                    "name": resource.name,
                    "description": resource.description,
                    "mimeType": resource.mime_type,
                })
            })
            .collect();
        print_json(&json!(resources_json))?;
    } else {
        println!("Available MCP resources:");
        for resource in resources {
            println!(
                "  {} - {}",
                resource.uri,
                resource.description.as_deref().unwrap_or("")
            );
        }
    }
    Ok(())
}

fn cmd_agent_call_tool(
    ctx: &AppCtx,
    name: String,
    args_str: Option<String>,
    json: bool,
) -> Result<(), String> {
    use crate::agent::mcp::McpService;
    use std::collections::HashMap;

    let security = gateway_security(ctx);
    let service = AppLyMcpService::new(
        security,
        ctx.data_root.clone(),
        ctx.contents_dir.clone(),
        ctx.config.allowed_commands.clone(),
    );

    // Parse arguments
    let args: HashMap<String, Value> = if let Some(args_str) = args_str {
        serde_json::from_str(&args_str).map_err(|e| format!("Invalid JSON arguments: {}", e))?
    } else {
        HashMap::new()
    };

    // Call the tool using the trait
    let result = tokio::runtime::Runtime::new()
        .map_err(|e| format!("Failed to create tokio runtime: {}", e))?
        .block_on(async { McpService::call_tool(&service, &name, args).await });

    match result {
        Ok(response) => {
            let failed = response.is_error.unwrap_or(false);
            if json {
                print_json(&json!({
                    "content": response.data(),
                    "isError": response.is_error,
                }))?;
            } else {
                match response.data() {
                    Value::String(text) => println!("{}", text),
                    data => {
                        let text = serde_json::to_string_pretty(&data)
                            .map_err(|e| format!("Failed to serialize data: {}", e))?;
                        println!("{}", text);
                    }
                }
            }
            if failed {
                // The tool ran and failed in-band: the message is already
                // printed above, the exit code says it failed.
                return Err(format!("tool {name} failed"));
            }
            Ok(())
        }
        Err(error) => {
            if json {
                print_json(&json!({
                    "error": {
                        "code": error.code,
                        "message": error.message,
                        "data": error.data,
                    }
                }))?;
            } else {
                eprintln!("Error: {} (code: {})", error.message, error.code);
            }
            Err(error.message)
        }
    }
}

fn cmd_agent_read_resource(ctx: &AppCtx, uri: String, json: bool) -> Result<(), String> {
    use crate::agent::mcp::McpService;

    let security = gateway_security(ctx);
    let service = AppLyMcpService::new(
        security,
        ctx.data_root.clone(),
        ctx.contents_dir.clone(),
        ctx.config.allowed_commands.clone(),
    );

    // Read the resource using the trait
    let result = tokio::runtime::Runtime::new()
        .map_err(|e| format!("Failed to create tokio runtime: {}", e))?
        .block_on(async { McpService::read_resource(&service, &uri).await });

    match result {
        Ok(response) => {
            if json {
                let contents_json: Vec<_> = response
                    .contents
                    .iter()
                    .map(|content| {
                        json!({
                            "uri": content.uri,
                            "mimeType": content.mime_type,
                            "text": content.text,
                        })
                    })
                    .collect();
                print_json(&json!(contents_json))?;
            } else {
                for content in response.contents {
                    println!("{}", content.text);
                }
            }
            Ok(())
        }
        Err(error) => {
            if json {
                print_json(&json!({
                    "error": {
                        "code": error.code,
                        "message": error.message,
                        "data": error.data,
                    }
                }))?;
            } else {
                eprintln!("Error: {} (code: {})", error.message, error.code);
            }
            Err(error.message)
        }
    }
}

fn cmd_run(
    ctx: &AppCtx,
    name: Option<String>,
    args: Vec<String>,
    json: bool,
) -> Result<i32, String> {
    let processes = ProcessState::new(ctx.config.allowed_commands.clone(), ctx.config_dir.clone());
    let Some(name) = name else {
        let list = processes.list();
        if json {
            print_json(&json!({
                "config": ctx.config_path,
                "allowedCommands": list,
            }))?;
        } else if list.is_empty() {
            println!("no [[allowedCommands]] in {}", ctx.config_path.display());
        } else {
            println!("allowedCommands from {}:", ctx.config_path.display());
            for command in list {
                println!("  {}  ({})", command.name, command.program);
            }
        }
        return Ok(0);
    };
    let result = processes.run_sync(&name, args, None, None)?;
    if json {
        print_json(&json!({
            "stdout": result.stdout,
            "stderr": result.stderr,
            "code": result.code,
            "signal": result.signal,
            "timedOut": result.timed_out,
        }))?;
    } else {
        print!("{}", result.stdout);
        eprint!("{}", result.stderr);
    }
    if result.timed_out {
        return Ok(124);
    }
    Ok(result.code.unwrap_or(1))
}

fn execute(cli: Cli) -> Result<i32, String> {
    match cli.command {
        Command::Help => {
            print!("{USAGE}");
            Ok(0)
        }
        Command::Info => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_info(&ctx, cli.json)?;
            Ok(0)
        }
        Command::Ai {
            prompt,
            stream,
            instructions,
            temperature,
            max_tokens,
            schema,
            tools,
        } => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_ai(
                &ctx,
                prompt,
                stream,
                instructions,
                temperature,
                max_tokens,
                schema,
                tools,
                cli.json,
            )?;
            Ok(0)
        }
        Command::DbQuery { db, sql, params } => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_db(&ctx, false, db, sql, params)?;
            Ok(0)
        }
        Command::DbExec { db, sql, params } => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_db(&ctx, true, db, sql, params)?;
            Ok(0)
        }
        command @ (Command::FileRead { .. }
        | Command::FileWrite { .. }
        | Command::FileDelete { .. }) => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_file(&ctx, &command, cli.json)?;
            Ok(0)
        }
        Command::Fetch { url, method, body } => {
            let _ctx = load_ctx(cli.config.as_deref())?;
            cmd_fetch(url, method, body, cli.json)?;
            Ok(0)
        }
        Command::Run { name, args } => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_run(&ctx, name, args, cli.json)
        }
        Command::AgentListTools => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_agent_list_tools(&ctx, cli.json)?;
            Ok(0)
        }
        Command::AgentListResources => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_agent_list_resources(&ctx, cli.json)?;
            Ok(0)
        }
        Command::AgentCallTool { name, args } => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_agent_call_tool(&ctx, name, args, cli.json)?;
            Ok(0)
        }
        Command::AgentReadResource { uri } => {
            let ctx = load_ctx(cli.config.as_deref())?;
            cmd_agent_read_resource(&ctx, uri, cli.json)?;
            Ok(0)
        }
    }
}

#[cfg(windows)]
fn attach_parent_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn AllocConsole() -> i32;
        fn GetConsoleWindow() -> *mut core::ffi::c_void;
    }
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFFFFFF;
    unsafe {
        if GetConsoleWindow().is_null() {
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                let _ = AllocConsole();
            }
        }
    }
}

fn run_mcp_server(
    config_override: Option<&Path>,
    port: u16,
    token: Option<&str>,
) -> Result<(), String> {
    use crate::agent::mcp_server::McpServer;
    use crate::agent::security::SecurityValidator;
    use std::net::SocketAddr;

    // Load configuration
    let discovery = match discover_config_headless(config_override) {
        Ok(discovery) => discovery,
        Err(DiscoverError::Missing(searched)) => {
            return Err(missing_config_message(&searched));
        }
        Err(DiscoverError::Failed(message)) => return Err(message),
    };

    let resolved = resolve_paths(&discovery.config, &discovery.config_dir)?;

    // Security from the [mcp.security] table. Token precedence:
    // --mcp-token, then APP_LY_MCP_TOKEN, then the table's `token`.
    let mcp_security = discovery
        .config
        .mcp
        .as_ref()
        .and_then(|m| m.security.clone());
    let token = crate::agent::mcp_server::resolve_token(
        token,
        discovery
            .config
            .mcp
            .as_ref()
            .and_then(|m| m.token.as_deref()),
    );
    let security = SecurityValidator::from_mcp_config(
        &mcp_security,
        discovery.config.allowed_commands.clone(),
        resolved.data_root.clone(),
        token,
    );

    // Create MCP service
    let service = AppLyMcpService::new(
        security.clone(),
        resolved.data_root.clone(),
        resolved.contents_dir.clone(),
        discovery.config.allowed_commands.clone(),
    )
    .with_config_dir(discovery.config_dir.clone())
    .with_dev_menu(crate::config::effective_show_dev_menu(&discovery.config));

    // Create and start MCP server. Headless always binds loopback on the
    // CLI port: the `[mcp]` table's host/port/enabled are GUI settings.
    // `start` would refuse a non-loopback bind without a token anyway.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut mcp_server = McpServer::new(std::sync::Arc::new(service), security).with_addr(addr);

    // Start the server
    let rt = tokio::runtime::Runtime::new()
        .map_err(|e| format!("Failed to create tokio runtime: {}", e))?;

    rt.block_on(async {
        mcp_server
            .start()
            .map_err(|e| format!("Failed to start MCP server: {}", e))?;

        // Keep the server running until CTRL+C.
        tokio::signal::ctrl_c()
            .await
            .map_err(|e| format!("Failed to install CTRL+C handler: {}", e))
    })
}

/// `Some(code)` means this process was a CLI invocation and should exit.
/// `None` means launch the desktop app.
pub fn maybe_run() -> Option<i32> {
    let invocation = match parse(std::env::args().skip(1)) {
        Ok(invocation) => invocation,
        Err(message) => {
            #[cfg(windows)]
            attach_parent_console();
            eprintln!("{message}");
            eprintln!();
            eprint!("{USAGE}");
            return Some(2);
        }
    };

    match invocation {
        Invocation::Gui => None,
        Invocation::Cli(cli) => {
            #[cfg(windows)]
            attach_parent_console();
            // Children share the terminal's process group so Ctrl+C reaches
            // them too.
            crate::process::share_caller_process_group();
            let code = match execute(cli) {
                Ok(code) => code,
                Err(message) => {
                    eprintln!("{message}");
                    1
                }
            };
            crate::process::kill_all();
            crate::transfer::cleanup_clipboard_staging();
            Some(code)
        }
        Invocation::McpServer {
            config,
            port,
            token,
        } => {
            #[cfg(windows)]
            attach_parent_console();
            crate::process::share_caller_process_group();
            let code = match run_mcp_server(config.as_deref(), port, token.as_deref()) {
                // Serves until Ctrl+C, then exits: `None` would go on to
                // launch the desktop app.
                Ok(()) => 0,
                Err(message) => {
                    eprintln!("Failed to start MCP server: {message}");
                    1
                }
            };
            crate::process::kill_all();
            crate::transfer::cleanup_clipboard_staging();
            Some(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(line: &str) -> Invocation {
        parse(line.split_whitespace()).expect("parse")
    }

    #[test]
    fn no_args_launches_gui() {
        assert_eq!(parse(Vec::<String>::new()).unwrap(), Invocation::Gui);
    }

    #[test]
    fn unknown_positional_launches_gui() {
        assert_eq!(parse_line("not-a-command"), Invocation::Gui);
    }

    #[test]
    fn finder_psn_arg_is_ignored() {
        assert_eq!(parse_line("-psn_0_12345"), Invocation::Gui);
    }

    #[test]
    fn help_is_cli() {
        match parse_line("--help") {
            Invocation::Cli(cli) => assert_eq!(cli.command, Command::Help),
            other => panic!("expected cli, got {other:?}"),
        }
    }

    #[test]
    fn config_without_command_is_gui() {
        assert_eq!(parse_line("--config ./app.toml"), Invocation::Gui);
    }

    #[test]
    fn ai_prompt_and_flags() {
        let Invocation::Cli(cli) = parse(
            [
                "--config",
                "./app.toml",
                "ai",
                "--instructions",
                "be brief",
                "--temperature",
                "0.2",
                "--max-tokens",
                "64",
                "say",
                "hi",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap() else {
            panic!("expected cli");
        };
        assert_eq!(cli.config, Some(PathBuf::from("./app.toml")));
        match cli.command {
            Command::Ai {
                prompt,
                stream,
                instructions,
                temperature,
                max_tokens,
                schema,
                tools,
            } => {
                assert!(tools.is_empty(), "no tools unless --tool names them");
                assert_eq!(prompt, "say hi");
                assert!(!stream);
                assert_eq!(instructions.as_deref(), Some("be brief"));
                assert_eq!(temperature, Some(0.2));
                assert_eq!(max_tokens, Some(64));
                assert!(schema.is_none());
            }
            other => panic!("expected ai, got {other:?}"),
        }
    }

    #[test]
    fn run_forwards_flags_to_the_child() {
        let Invocation::Cli(cli) = parse_line("run git status --oneline") else {
            panic!("expected cli");
        };
        match cli.command {
            Command::Run { name, args } => {
                assert_eq!(name.as_deref(), Some("git"));
                assert_eq!(args, vec!["status", "--oneline"]);
            }
            other => panic!("expected run, got {other:?}"),
        }
        assert!(cli.config.is_none());
    }

    #[test]
    fn db_query_parses_sql_and_params() {
        let Invocation::Cli(cli) = parse(
            [
                "db",
                "query",
                "notes.db",
                "--params",
                "[1]",
                "select * from notes where id = ?",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap() else {
            panic!("expected cli");
        };
        match cli.command {
            Command::DbQuery { db, sql, params } => {
                assert_eq!(db, "notes.db");
                assert_eq!(sql, "select * from notes where id = ?");
                assert_eq!(params.as_deref(), Some("[1]"));
            }
            other => panic!("expected db query, got {other:?}"),
        }
    }

    #[test]
    fn headless_config_override_loads_toml() {
        let dir = std::env::temp_dir().join(format!(
            "app-ly-cli-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        std::fs::write(dir.join("ui/index.html"), "<html></html>").unwrap();
        let toml_path = dir.join("app.toml");
        std::fs::write(
            &toml_path,
            r#"
icon = "icon.png"
name = "Cli Test"
contents = "ui"
dataPath = "data"
"#,
        )
        .unwrap();

        let ctx = load_ctx(Some(&toml_path)).expect("load_ctx");
        assert_eq!(ctx.config.name, "Cli Test");
        assert_eq!(ctx.config_dir, dir.canonicalize().unwrap_or(dir.clone()));
        assert!(ctx.data_root.ends_with("data"));
        assert!(ctx.config_path.ends_with("app.toml"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_without_name_lists_commands() {
        let Invocation::Cli(cli) = parse_line("run") else {
            panic!("expected cli");
        };
        match cli.command {
            Command::Run { name, args } => {
                assert!(name.is_none());
                assert!(args.is_empty());
            }
            other => panic!("expected run, got {other:?}"),
        }
    }

    fn write_cli_app(dir: &std::path::Path, extra: &str) -> std::path::PathBuf {
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        std::fs::write(dir.join("ui/index.html"), "<html></html>").unwrap();
        let toml_path = dir.join("app.toml");
        std::fs::write(
            &toml_path,
            format!(
                r#"
icon = "icon.png"
name = "Cli Test"
contents = "ui"
dataPath = "data"
{extra}
"#
            ),
        )
        .unwrap();
        toml_path
    }

    #[test]
    fn run_honors_allowlist_from_app_toml() {
        let dir = std::env::temp_dir().join(format!(
            "app-ly-cli-run-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let toml_path = write_cli_app(
            &dir,
            r#"
[[allowedCommands]]
name = "echo"
program = "echo"
"#,
        );
        let ctx = load_ctx(Some(&toml_path)).expect("load_ctx");

        let code = cmd_run(&ctx, Some("echo".into()), vec!["ok".into()], false).unwrap();
        assert_eq!(code, 0);

        let error = cmd_run(&ctx, Some("git".into()), vec!["status".into()], false).unwrap_err();
        assert!(
            error.contains("git") && error.contains("echo"),
            "unexpected error: {error}"
        );

        let processes = std::sync::Arc::new(ProcessState::new(
            ctx.config.allowed_commands.clone(),
            ctx.config_dir.clone(),
        ));
        let dispatch = command_dispatch(processes);
        let value = dispatch("echo", json!({ "args": ["from-tool"] }));
        assert_eq!(value["stdout"].as_str().unwrap().trim(), "from-tool");
        let denied = dispatch("git", json!({ "args": ["status"] }));
        assert!(
            denied["error"]
                .as_str()
                .is_some_and(|text| text.contains("git")),
            "unexpected tool error: {denied}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cli_test_dir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "app-ly-cli-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ))
    }

    #[test]
    fn ai_tools_are_opt_in_and_repeatable() {
        let Invocation::Cli(cli) = parse_line("ai --tool echo --tool git --tool echo say hi")
        else {
            panic!("expected cli");
        };
        match cli.command {
            Command::Ai { prompt, tools, .. } => {
                assert_eq!(prompt, "say hi");
                assert_eq!(tools, vec!["echo", "git"]);
            }
            other => panic!("expected ai, got {other:?}"),
        }
        assert!(parse_line_err("ai --tool").contains("--tool"));
    }

    fn parse_line_err(line: &str) -> String {
        parse(line.split_whitespace()).unwrap_err()
    }

    fn command(name: &str, args: Option<&[&str]>, extra: Option<&str>) -> CommandEntry {
        CommandEntry {
            name: name.into(),
            program: name.into(),
            args: args.map(|list| list.iter().map(|a| a.to_string()).collect()),
            extra_args: extra.map(str::to_string),
            max_args: None,
            cwd: None,
            timeout_ms: None,
            env: None,
        }
    }

    #[test]
    fn selected_tools_expose_only_named_entries_and_warn_on_unrestricted() {
        let commands = vec![
            command("git", Some(&["^status$"]), None),
            command("ls", None, Some("^[\\w.-]+$")),
            command("sh", None, None),
        ];
        let mut warnings = Vec::new();

        // Nothing named, nothing exposed — not even the restricted entries.
        let none = selected_tools(&commands, &[], |w| warnings.push(w)).unwrap();
        assert!(none.is_empty());

        let picked = selected_tools(&commands, &["ls".into(), "git".into()], |w| {
            warnings.push(w)
        })
        .unwrap();
        let names: Vec<&str> = picked.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["ls", "git"]);
        assert!(warnings.is_empty(), "{warnings:?}");

        // An unrestricted entry comes only when named, with a warning.
        let picked = selected_tools(&commands, &["sh".into()], |w| warnings.push(w)).unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("unrestricted"), "{warnings:?}");

        let error = selected_tools(&commands, &["rm".into()], |_| {}).unwrap_err();
        assert!(error.contains("rm") && error.contains("git"), "{error}");
        let error = selected_tools(&[], &["rm".into()], |_| {}).unwrap_err();
        assert!(error.contains("no [[allowedCommands]]"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn ai_tool_calls_are_capped_per_run() {
        let processes = Arc::new(ProcessState::new(
            vec![command("echo", None, None)],
            std::env::temp_dir(),
        ));
        let dispatch = command_dispatch(processes);
        for _ in 0..MAX_AI_TOOL_CALLS {
            let value = dispatch("echo", json!({ "args": ["ok"] }));
            assert_eq!(value["stdout"].as_str().unwrap().trim(), "ok");
        }
        let refused = dispatch("echo", json!({ "args": ["ok"] }));
        assert!(
            refused["error"]
                .as_str()
                .is_some_and(|text| text.contains("limit")),
            "{refused}"
        );
    }

    #[test]
    fn info_never_prints_harness_env_or_tokens() {
        let dir = cli_test_dir("info");
        let toml_path = write_cli_app(
            &dir,
            r#"
[webdriver]
token = "wd-secret-token"

[mcp]
token = "mcp-secret-token"

[agent]

[[agent.harnesses]]
name = "claude"
executable = "/opt/secret-bin/claude"
env = { ANTHROPIC_API_KEY = "sk-secret-key" }
"#,
        );
        let ctx = load_ctx(Some(&toml_path)).expect("load_ctx");
        let settings = load_settings(&ctx.config, &ctx.config_dir);
        let text = info_json(&ctx, &settings, &Value::Null).to_string();
        for secret in [
            "wd-secret-token",
            "mcp-secret-token",
            "sk-secret-key",
            "ANTHROPIC_API_KEY",
            "secret-bin",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert!(text.contains("claude"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
