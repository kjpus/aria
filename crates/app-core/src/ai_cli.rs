//! Provider-agnostic desktop AI CLI runner and adapters.
//!
//! Each supported CLI tool implements [`AiCliAdapter`]. Supports
//! [`AntigravityCliAdapter`] (`agy`) and [`GeminiCliAdapter`] (`gemini`),
//! running strictly project-free inside an isolated temporary directory.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use aria_domain::{
    log_diagnostic, AiCliProvider, AiModelOption, AiNotesSettings, DiagnosticLogLevel,
    DiagnosticSubsystem,
};
use serde_json::{json, Value};

#[cfg(not(target_os = "android"))]
use std::process::Stdio;
#[cfg(not(target_os = "android"))]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

const DEFAULT_CLI_TIMEOUT_SECS: u64 = 120;
const TEST_CLI_TIMEOUT_SECS: u64 = 45;
const LIST_MODELS_TIMEOUT_SECS: u64 = 25;
#[cfg(not(target_os = "android"))]
const MAX_CLI_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct AiCliRequest<'a> {
    pub system_prompt: &'a str,
    pub user_prompt: &'a str,
    pub structured_json: bool,
    pub include_sections: bool,
    pub custom_schema: Option<Value>,
    pub model: Option<&'a str>,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiCliResponse {
    pub text: String,
    pub reported_model: Option<String>,
}

#[derive(Debug)]
struct CliInvocationSpec {
    args: Vec<String>,
    stdin_payload: Option<String>,
    extra_env: Vec<(String, String)>,
}

#[derive(Debug)]
struct RawCliOutput {
    exit_code: Option<i32>,
    success: bool,
    stdout: String,
    stderr: String,
}

/// Cleans up per-invocation scratch paths (empty working directory and optional
/// schema file) even when the async future is cancelled or errors out.
struct TempCleanupGuard {
    paths: Vec<PathBuf>,
}

impl TempCleanupGuard {
    fn new() -> Self {
        Self { paths: Vec::new() }
    }

    fn track(&mut self, path: PathBuf) {
        self.paths.push(path);
    }
}

impl Drop for TempCleanupGuard {
    fn drop(&mut self) {
        for path in self.paths.iter().rev() {
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(path);
            } else if path.exists() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

trait AiCliAdapter: Send + Sync {
    fn display_name(&self) -> &'static str;
    fn default_binary_names(&self) -> &'static [&'static str];
    fn fallback_install_dirs(&self) -> Vec<PathBuf>;
    fn default_model_presets(&self) -> Vec<AiModelOption>;
    fn auth_help_hint(&self) -> &'static str;

    fn build_invocation(
        &self,
        request: &AiCliRequest<'_>,
        schema_file: Option<&Path>,
    ) -> Result<CliInvocationSpec, String>;

    fn parse_stdout(
        &self,
        stdout: &str,
        stderr: &str,
        structured_json: bool,
    ) -> Result<AiCliResponse, String>;

    fn list_models_args(&self) -> Option<Vec<String>> {
        None
    }

    fn parse_models_stdout(&self, _stdout: &str) -> Vec<AiModelOption> {
        Vec::new()
    }

    fn format_cli_error(&self, exit_code: Option<i32>, stdout: &str, stderr: &str) -> String;
}

fn adapter_for(provider: AiCliProvider) -> &'static dyn AiCliAdapter {
    match provider {
        AiCliProvider::Antigravity => &ANTIGRAVITY_CLI_ADAPTER,
        AiCliProvider::Gemini => &GEMINI_CLI_ADAPTER,
    }
}

/// Returns `(max_catalog_chars, max_catalog_tracks)` appropriate for the active
/// AI transport/CLI provider so large libraries are cleanly pre-filtered
/// without overflowing OS command-line limits (e.g. Windows 32 KB `CreateProcessW`
/// limit for `--print` arguments) or context budgets.
pub fn recommended_catalog_prompt_budget(settings: &AiNotesSettings) -> (usize, usize) {
    match settings.transport {
        aria_domain::AiNotesTransport::Api => (96_000, 2_200),
        aria_domain::AiNotesTransport::Cli => match settings.cli_provider {
            AiCliProvider::Antigravity => (20_000, 400),
            AiCliProvider::Gemini => (96_000, 2_200),
        },
    }
}

pub fn cli_supported() -> bool {
    !cfg!(target_os = "android")
}

pub fn cli_provider_display_name(provider: AiCliProvider) -> &'static str {
    adapter_for(provider).display_name()
}

/// Pure filesystem / PATH lookup safe to call during startup hydration
/// (never spawns a subprocess).
pub fn resolve_cli_binary_for(
    provider: AiCliProvider,
    custom_path: &str,
) -> Option<PathBuf> {
    if !cli_supported() {
        return None;
    }
    let adapter = adapter_for(provider);
    resolve_binary_with_search(
        custom_path,
        adapter.default_binary_names(),
        &adapter.fallback_install_dirs(),
    )
}

pub async fn generate_via_cli(
    settings: &AiNotesSettings,
    system_prompt: &str,
    user_prompt: &str,
    structured_json: bool,
    include_sections: bool,
) -> Result<AiCliResponse, String> {
    if !cli_supported() {
        return Err("Local CLI AI providers are only supported on desktop.".to_string());
    }

    let adapter = adapter_for(settings.cli_provider);
    let binary = resolve_cli_binary_for(settings.cli_provider, &settings.cli_binary_path)
        .ok_or_else(|| missing_cli_error(adapter, &settings.cli_binary_path))?;

    let model = trimmed_non_empty(&settings.cli_model);
    let request = AiCliRequest {
        system_prompt,
        user_prompt,
        structured_json,
        include_sections,
        custom_schema: None,
        model,
        timeout_secs: DEFAULT_CLI_TIMEOUT_SECS,
    };

    log_diagnostic(
        DiagnosticSubsystem::General,
        DiagnosticLogLevel::Info,
        format!(
            "Running {} at '{}' (model={}, structured={structured_json})",
            adapter.display_name(),
            binary.display(),
            model.unwrap_or("default")
        ),
        None,
    );

    run_adapter_request(adapter, &binary, &request).await
}

pub async fn generate_via_cli_with_schema(
    settings: &AiNotesSettings,
    system_prompt: &str,
    user_prompt: &str,
    schema: Option<Value>,
    timeout_secs: u64,
) -> Result<AiCliResponse, String> {
    if !cli_supported() {
        return Err("Local CLI AI providers are only supported on desktop.".to_string());
    }

    let adapter = adapter_for(settings.cli_provider);
    let binary = resolve_cli_binary_for(settings.cli_provider, &settings.cli_binary_path)
        .ok_or_else(|| missing_cli_error(adapter, &settings.cli_binary_path))?;

    let model = trimmed_non_empty(&settings.cli_model);
    let structured_json = schema.is_some();
    let request = AiCliRequest {
        system_prompt,
        user_prompt,
        structured_json,
        include_sections: false,
        custom_schema: schema,
        model,
        timeout_secs,
    };

    log_diagnostic(
        DiagnosticSubsystem::General,
        DiagnosticLogLevel::Info,
        format!(
            "Running {} for library task at '{}' (model={}, structured={structured_json})",
            adapter.display_name(),
            binary.display(),
            model.unwrap_or("default")
        ),
        None,
    );

    run_adapter_request(adapter, &binary, &request).await
}

pub async fn test_cli_connection(settings: &AiNotesSettings) -> Result<String, String> {
    if !cli_supported() {
        return Err("Local CLI AI providers are only supported on desktop.".to_string());
    }

    let adapter = adapter_for(settings.cli_provider);
    let binary = resolve_cli_binary_for(settings.cli_provider, &settings.cli_binary_path)
        .ok_or_else(|| missing_cli_error(adapter, &settings.cli_binary_path))?;

    let model = trimmed_non_empty(&settings.cli_model);
    let request = AiCliRequest {
        system_prompt: "Reply briefly with OK.",
        user_prompt: "Respond with OK.",
        structured_json: false,
        include_sections: false,
        custom_schema: None,
        model,
        timeout_secs: TEST_CLI_TIMEOUT_SECS,
    };

    let response = run_adapter_request(adapter, &binary, &request).await?;
    let active_model = response
        .reported_model
        .as_deref()
        .or(model)
        .unwrap_or("CLI default");
    let preview = truncate_chars(response.text.trim(), 48);

    Ok(format!(
        "Connected via {} ({}) at {} (response: \"{}\").",
        adapter.display_name(),
        active_model,
        binary.display(),
        preview
    ))
}

pub async fn list_cli_models(settings: &AiNotesSettings) -> Result<Vec<AiModelOption>, String> {
    if !cli_supported() {
        return Err("Local CLI AI providers are only supported on desktop.".to_string());
    }

    let adapter = adapter_for(settings.cli_provider);
    let Some(args) = adapter.list_models_args() else {
        return Ok(adapter.default_model_presets());
    };

    let binary = resolve_cli_binary_for(settings.cli_provider, &settings.cli_binary_path)
        .ok_or_else(|| missing_cli_error(adapter, &settings.cli_binary_path))?;

    let mut cleanup = TempCleanupGuard::new();
    let workdir = create_isolated_workdir(&mut cleanup)?;
    let spec = CliInvocationSpec {
        args,
        stdin_payload: None,
        extra_env: Vec::new(),
    };
    let output = execute_cli_invocation(
        &binary,
        &spec,
        &workdir,
        Duration::from_secs(LIST_MODELS_TIMEOUT_SECS),
    )
    .await?;

    if !output.success {
        return Err(adapter.format_cli_error(output.exit_code, &output.stdout, &output.stderr));
    }

    let parsed = adapter.parse_models_stdout(&output.stdout);
    if parsed.is_empty() {
        Ok(adapter.default_model_presets())
    } else {
        Ok(parsed)
    }
}

async fn run_adapter_request(
    adapter: &dyn AiCliAdapter,
    binary: &Path,
    request: &AiCliRequest<'_>,
) -> Result<AiCliResponse, String> {
    let mut cleanup = TempCleanupGuard::new();
    let workdir = create_isolated_workdir(&mut cleanup)?;

    let schema_file = if request.structured_json {
        let schema_json = request
            .custom_schema
            .clone()
            .unwrap_or_else(|| build_composition_json_schema(request.include_sections));
        let schema_path = write_temp_json_schema_file(&schema_json, &mut cleanup)?;
        Some(schema_path)
    } else {
        None
    };

    let spec = adapter.build_invocation(request, schema_file.as_deref())?;
    let output = execute_cli_invocation(
        binary,
        &spec,
        &workdir,
        Duration::from_secs(request.timeout_secs),
    )
    .await?;

    if !output.success {
        return Err(adapter.format_cli_error(output.exit_code, &output.stdout, &output.stderr));
    }

    adapter.parse_stdout(&output.stdout, &output.stderr, request.structured_json)
}

fn create_isolated_workdir(cleanup: &mut TempCleanupGuard) -> Result<PathBuf, String> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("aria-ai-cli-work-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create isolated CLI working directory: {e}"))?;
    cleanup.track(dir.clone());
    Ok(dir)
}

fn write_temp_json_schema_file(
    schema_json: &Value,
    cleanup: &mut TempCleanupGuard,
) -> Result<PathBuf, String> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("aria-ai-cli-schema-{}-{seq}.json", std::process::id()));
    let bytes = serde_json::to_vec(schema_json)
        .map_err(|e| format!("Failed to serialize JSON schema: {e}"))?;
    std::fs::write(&path, bytes)
        .map_err(|e| format!("Failed to write temporary JSON schema file: {e}"))?;
    cleanup.track(path.clone());
    Ok(path)
}

/// Standard JSON Schema (lowercase types) matching `RawAiCompositionJson` in `ai_context.rs`.
pub(crate) fn build_composition_json_schema(include_sections: bool) -> Value {
    let mut properties = json!({
        "title": { "type": "string" },
        "subtitle": { "type": "string" },
        "facts": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" },
                    "value": { "type": "string" }
                },
                "required": ["label", "value"]
            }
        },
        "formAndTonality": { "type": "string" },
        "themes": { "type": "string" },
        "historicalBackground": { "type": "string" }
    });

    let mut required = vec![
        "title",
        "formAndTonality",
        "themes",
        "historicalBackground",
    ];
    if include_sections {
        properties["sections"] = json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["title", "content"]
            }
        });
        required.push("sections");
    }

    json!({
        "type": "object",
        "properties": properties,
        "required": required
    })
}

fn missing_cli_error(adapter: &dyn AiCliAdapter, custom_path: &str) -> String {
    let trimmed = custom_path.trim();
    if !trimmed.is_empty() {
        format!(
            "{} executable not found at custom path '{}'. Check the path in Settings → AI Composition Notes → Advanced.",
            adapter.display_name(),
            trimmed
        )
    } else {
        let names = adapter.default_binary_names().join(" / ");
        format!(
            "{} ({names}) was not found in PATH or default install locations. Install it or set a custom executable path in Settings → AI Composition Notes → Advanced.",
            adapter.display_name()
        )
    }
}

fn trimmed_non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn resolve_binary_with_search(
    custom_path: &str,
    binary_names: &[&str],
    fallback_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(custom) = trimmed_non_empty(custom_path) {
        let path = PathBuf::from(custom);
        return is_runnable_file(&path).then_some(path);
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        search_dirs.extend(std::env::split_paths(&path_var));
    }
    for dir in fallback_dirs {
        if !search_dirs.iter().any(|existing| existing == dir) {
            search_dirs.push(dir.clone());
        }
    }

    let extensions = candidate_extensions();
    for dir in search_dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in binary_names {
            if let Some(found) = probe_binary_in_dir(&dir, name, &extensions) {
                return Some(found);
            }
        }
    }
    None
}

fn candidate_extensions() -> Vec<&'static str> {
    #[cfg(windows)]
    {
        // Prefer native .exe over .cmd/.bat shims, and intentionally skip .ps1
        // so PowerShell execution policies never block subprocess invocation.
        vec!["exe", "cmd", "bat", "com", ""]
    }
    #[cfg(not(windows))]
    {
        vec![""]
    }
}

fn probe_binary_in_dir(dir: &Path, name: &str, extensions: &[&str]) -> Option<PathBuf> {
    let name_path = Path::new(name);
    if name_path.extension().is_some() {
        let candidate = dir.join(name);
        return is_runnable_file(&candidate).then_some(candidate);
    }
    for ext in extensions {
        let candidate = if ext.is_empty() {
            dir.join(name)
        } else {
            dir.join(format!("{name}.{ext}"))
        };
        if is_runnable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_runnable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

#[cfg(not(target_os = "android"))]
async fn read_capped_string<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let mut limited = (&mut reader).take((max_bytes + 1) as u64);
    limited.read_to_end(&mut buf).await?;
    if buf.len() > max_bytes {
        buf.truncate(max_bytes);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(not(target_os = "android"))]
async fn execute_cli_invocation(
    binary: &Path,
    spec: &CliInvocationSpec,
    workdir: &Path,
    timeout: Duration,
) -> Result<RawCliOutput, String> {
    let mut command = build_platform_command(binary, &spec.args);
    command
        .current_dir(workdir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if spec.stdin_payload.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }

    for (key, value) in &spec.extra_env {
        command.env(key, value);
    }

    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().map_err(|e| {
        format!(
            "Failed to launch CLI '{}': {e}",
            binary.display()
        )
    })?;

    if let Some(payload) = spec.stdin_payload.as_deref() {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(payload.as_bytes())
                .await
                .map_err(|e| format!("Failed writing prompt to CLI stdin: {e}"))?;
            let _ = stdin.shutdown().await;
        }
    }

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to capture CLI stdout.".to_string())?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "Failed to capture CLI stderr.".to_string())?;

    let wait_future = async {
        let (stdout_res, stderr_res, status_res) = tokio::join!(
            read_capped_string(stdout_pipe, MAX_CLI_OUTPUT_BYTES),
            read_capped_string(stderr_pipe, MAX_CLI_OUTPUT_BYTES),
            child.wait(),
        );
        let status = status_res.map_err(|e| format!("Failed waiting for CLI process: {e}"))?;
        let stdout = stdout_res.map_err(|e| format!("Failed reading CLI stdout: {e}"))?;
        let stderr = stderr_res.map_err(|e| format!("Failed reading CLI stderr: {e}"))?;
        Ok::<RawCliOutput, String>(RawCliOutput {
            exit_code: status.code(),
            success: status.success(),
            stdout,
            stderr,
        })
    };

    match tokio::time::timeout(timeout, wait_future).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(format!(
                "CLI timed out after {} seconds.",
                timeout.as_secs()
            ))
        }
    }
}

#[cfg(target_os = "android")]
async fn execute_cli_invocation(
    _binary: &Path,
    _spec: &CliInvocationSpec,
    _workdir: &Path,
    _timeout: Duration,
) -> Result<RawCliOutput, String> {
    Err("Local CLI AI providers are only supported on desktop.".to_string())
}

#[cfg(not(target_os = "android"))]
fn build_platform_command(binary: &Path, args: &[String]) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let is_batch_shim = binary
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
        if is_batch_shim {
            let mut cmd = tokio::process::Command::new("cmd.exe");
            cmd.arg("/D").arg("/S").arg("/C").arg(binary);
            cmd.args(args);
            return cmd;
        }
    }
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(args);
    cmd
}

/// Extracts the outermost balanced `{ ... }` JSON object from raw text,
/// ignoring any leading/trailing log lines or markdown prose.
pub(crate) fn extract_outermost_json_object(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (rel_idx, ch) in raw[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let end = start + rel_idx + ch.len_utf8();
                    return Some(&raw[start..end]);
                }
            }
            _ => {}
        }
    }
    None
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", truncated.trim_end())
    } else {
        truncated
    }
}

// ---------------------------------------------------------------------------
// Antigravity CLI (`agy`) Adapter
// ---------------------------------------------------------------------------

struct AntigravityCliAdapter;

static ANTIGRAVITY_CLI_ADAPTER: AntigravityCliAdapter = AntigravityCliAdapter;

impl AiCliAdapter for AntigravityCliAdapter {
    fn display_name(&self) -> &'static str {
        "Antigravity CLI"
    }

    fn default_binary_names(&self) -> &'static [&'static str] {
        &["agy"]
    }

    fn fallback_install_dirs(&self) -> Vec<PathBuf> {
        let mut dirs_out = Vec::new();
        #[cfg(windows)]
        {
            if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
                dirs_out.push(PathBuf::from(local_app_data).join("agy").join("bin"));
            }
            if let Some(home) = dirs::home_dir() {
                dirs_out.push(home.join(".local").join("bin"));
            }
        }
        #[cfg(not(windows))]
        {
            if let Some(home) = dirs::home_dir() {
                dirs_out.push(home.join(".local").join("bin"));
                dirs_out.push(home.join(".agy").join("bin"));
            }
            dirs_out.push(PathBuf::from("/opt/homebrew/bin"));
            dirs_out.push(PathBuf::from("/usr/local/bin"));
        }
        dirs_out
    }

    fn default_model_presets(&self) -> Vec<AiModelOption> {
        vec![
            AiModelOption {
                id: "gemini-4-hydrogen-low".to_string(),
                display_name: "Gemini Hydrogen (Low) — Fast".to_string(),
                description: Some("Fastest Antigravity model for quick composition notes".to_string()),
            },
            AiModelOption {
                id: "gemini-4-hydrogen-medium".to_string(),
                display_name: "Gemini Hydrogen (Medium)".to_string(),
                description: Some("Balanced speed and quality".to_string()),
            },
            AiModelOption {
                id: "gemini-4-neon-medium".to_string(),
                display_name: "Gemini Neon (Medium)".to_string(),
                description: Some("Flagship reasoning model (paid plans)".to_string()),
            },
            AiModelOption {
                id: "gemini-4-neon-high".to_string(),
                display_name: "Gemini Neon (High)".to_string(),
                description: Some("Deep musicological reasoning (paid plans)".to_string()),
            },
            AiModelOption {
                id: "gemini-4-carbon-medium".to_string(),
                display_name: "Gemini Carbon (Medium)".to_string(),
                description: Some("Frontier Gemini model (paid plans)".to_string()),
            },
        ]
    }

    fn auth_help_hint(&self) -> &'static str {
        "Run `agy login` in a terminal to sign in to Antigravity CLI."
    }

    fn build_invocation(
        &self,
        request: &AiCliRequest<'_>,
        schema_file: Option<&Path>,
    ) -> Result<CliInvocationSpec, String> {
        // Launch strictly without --project, --new-project, or --add-dir so
        // Antigravity CLI runs project-free inside our empty scratch directory.
        let mut args = vec![
            "--output-format".to_string(),
            "json".to_string(),
            "--disable-slash-commands".to_string(),
            "--print-timeout".to_string(),
            format!("{}s", request.timeout_secs),
        ];

        if let Some(model) = request.model.and_then(trimmed_non_empty) {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        if let Some(schema_path) = schema_file {
            args.push("--json-schema".to_string());
            args.push(schema_path.to_string_lossy().into_owned());
        }

        let prompt = format_antigravity_prompt(
            request.system_prompt,
            request.user_prompt,
            request.structured_json,
        );
        args.push("--print".to_string());
        args.push(prompt);

        Ok(CliInvocationSpec {
            args,
            stdin_payload: None,
            extra_env: Vec::new(),
        })
    }

    fn parse_stdout(
        &self,
        stdout: &str,
        stderr: &str,
        structured_json: bool,
    ) -> Result<AiCliResponse, String> {
        let trimmed = stdout.trim();
        let json_slice = extract_outermost_json_object(trimmed).unwrap_or(trimmed);

        if let Ok(envelope) = serde_json::from_str::<Value>(json_slice) {
            if let Some(status) = envelope.get("status").and_then(Value::as_str) {
                if !status.eq_ignore_ascii_case("SUCCESS") {
                    let detail = envelope
                        .get("error")
                        .and_then(Value::as_str)
                        .or_else(|| envelope.get("message").and_then(Value::as_str))
                        .or_else(|| envelope.get("response").and_then(Value::as_str))
                        .unwrap_or("unknown error");
                    return Err(enrich_auth_hint(
                        format!(
                            "Antigravity CLI returned status {status}: {}",
                            truncate_chars(detail.trim(), 240)
                        ),
                        self.auth_help_hint(),
                    ));
                }
            }

            let reported_model = envelope
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if structured_json {
                if let Some(structured) = envelope.get("structured_output").filter(|v| v.is_object())
                {
                    let serialized = serde_json::to_string(structured).map_err(|e| {
                        format!("Failed to serialize Antigravity CLI structured_output: {e}")
                    })?;
                    return Ok(AiCliResponse {
                        text: serialized,
                        reported_model,
                    });
                }
            }

            if let Some(response_text) = envelope
                .get("response")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(AiCliResponse {
                    text: response_text.to_string(),
                    reported_model,
                });
            }

            return Err("Antigravity CLI returned an empty response.".to_string());
        }

        // Fallback if stdout wasn't a JSON envelope (e.g., plain text error).
        if !trimmed.is_empty() {
            let lower = trimmed.to_lowercase();
            if lower.starts_with("error:") || lower.contains("not logged into") {
                return Err(enrich_auth_hint(
                    format!("Antigravity CLI error: {}", truncate_chars(trimmed, 240)),
                    self.auth_help_hint(),
                ));
            }
            return Ok(AiCliResponse {
                text: trimmed.to_string(),
                reported_model: None,
            });
        }

        let err_snippet = truncate_chars(stderr.trim(), 240);
        if err_snippet.is_empty() {
            Err("Antigravity CLI produced no output.".to_string())
        } else {
            Err(enrich_auth_hint(
                format!("Antigravity CLI error: {err_snippet}"),
                self.auth_help_hint(),
            ))
        }
    }

    fn list_models_args(&self) -> Option<Vec<String>> {
        Some(vec!["models".to_string()])
    }

    fn parse_models_stdout(&self, stdout: &str) -> Vec<AiModelOption> {
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        for line in stdout.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some((raw_id, raw_name)) = trimmed.split_once('\t') else {
                continue;
            };
            let id = raw_id.trim();
            let display_name = raw_name.trim();
            if id.is_empty() || id.contains(' ') || !seen.insert(id.to_string()) {
                continue;
            }
            models.push(AiModelOption {
                id: id.to_string(),
                display_name: if display_name.is_empty() {
                    id.to_string()
                } else {
                    display_name.to_string()
                },
                description: None,
            });
        }
        models
    }

    fn format_cli_error(&self, exit_code: Option<i32>, stdout: &str, stderr: &str) -> String {
        let detail = [stderr.trim(), stdout.trim()]
            .into_iter()
            .find(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 260))
            .unwrap_or_else(|| "no error details returned".to_string());

        let base = match exit_code {
            Some(code) => format!("Antigravity CLI exited with code {code}: {detail}"),
            None => format!("Antigravity CLI failed: {detail}"),
        };
        enrich_auth_hint(base, self.auth_help_hint())
    }
}

fn format_antigravity_prompt(
    system_prompt: &str,
    user_prompt: &str,
    structured_json: bool,
) -> String {
    let tool_guard = "Answer strictly from your own knowledge and the data provided in this prompt. Do not invoke any tools, do not run shell commands, and do not inspect or create files.";
    if structured_json {
        format!("{system_prompt}\n{tool_guard}\n\n{user_prompt}")
    } else {
        format!("{system_prompt} {tool_guard}\n\n{user_prompt}")
    }
}

// ---------------------------------------------------------------------------
// Gemini CLI (`gemini`) Adapter
// ---------------------------------------------------------------------------

struct GeminiCliAdapter;

static GEMINI_CLI_ADAPTER: GeminiCliAdapter = GeminiCliAdapter;

impl AiCliAdapter for GeminiCliAdapter {
    fn display_name(&self) -> &'static str {
        "Gemini CLI"
    }

    fn default_binary_names(&self) -> &'static [&'static str] {
        &["gemini"]
    }

    fn fallback_install_dirs(&self) -> Vec<PathBuf> {
        let mut dirs_out = Vec::new();
        #[cfg(windows)]
        {
            if let Some(app_data) = std::env::var_os("APPDATA") {
                dirs_out.push(PathBuf::from(app_data).join("npm"));
            }
            if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
                dirs_out.push(PathBuf::from(local_app_data).join("npm"));
            }
            if let Some(home) = dirs::home_dir() {
                dirs_out.push(home.join(".local").join("bin"));
            }
        }
        #[cfg(not(windows))]
        {
            if let Some(home) = dirs::home_dir() {
                dirs_out.push(home.join(".npm-global").join("bin"));
                dirs_out.push(home.join(".local").join("bin"));
            }
            dirs_out.push(PathBuf::from("/opt/homebrew/bin"));
            dirs_out.push(PathBuf::from("/usr/local/bin"));
        }
        dirs_out
    }

    fn default_model_presets(&self) -> Vec<AiModelOption> {
        vec![
            AiModelOption {
                id: "gemini-2.5-flash".to_string(),
                display_name: "Gemini 2.5 Flash (Recommended)".to_string(),
                description: Some("Fast, accurate model for notes, queries, and playlists".to_string()),
            },
            AiModelOption {
                id: "gemini-2.5-pro".to_string(),
                display_name: "Gemini 2.5 Pro".to_string(),
                description: Some("Deeper reasoning for complex library curation".to_string()),
            },
            AiModelOption {
                id: "gemini-2.5-flash-lite".to_string(),
                display_name: "Gemini 2.5 Flash-Lite".to_string(),
                description: Some("Lightweight and fastest".to_string()),
            },
            AiModelOption {
                id: "gemini-3-flash".to_string(),
                display_name: "Gemini 3 Flash".to_string(),
                description: Some("Next-generation fast Gemini model".to_string()),
            },
            AiModelOption {
                id: "gemini-3-pro".to_string(),
                display_name: "Gemini 3 Pro".to_string(),
                description: Some("Next-generation flagship reasoning model".to_string()),
            },
        ]
    }

    fn auth_help_hint(&self) -> &'static str {
        "Run `gemini` in a terminal to sign in with Google or configure GEMINI_API_KEY."
    }

    fn build_invocation(
        &self,
        request: &AiCliRequest<'_>,
        schema_file: Option<&Path>,
    ) -> Result<CliInvocationSpec, String> {
        let mut args = vec!["--output-format".to_string(), "json".to_string()];

        if let Some(model) = request.model.and_then(trimmed_non_empty) {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        // Keep argv tiny (safe on Windows 32 KB limit) and pipe full instructions,
        // optional JSON schema contract, and catalog context through stdin.
        let short_prompt = if request.structured_json {
            "Follow all instructions in stdin and respond with ONLY a valid JSON object matching the required schema (no markdown fences or extra commentary). Do not invoke tools or read files."
        } else {
            "Follow the instructions in stdin concisely without invoking tools or reading files."
        };
        args.push("--prompt".to_string());
        args.push(short_prompt.to_string());

        let mut stdin_parts = Vec::new();
        stdin_parts.push(request.system_prompt.trim().to_string());
        stdin_parts.push(
            "Do not call external tools, run shell commands, or inspect local files; use only the context provided here and your own knowledge."
                .to_string(),
        );
        if request.structured_json {
            let schema_text = if let Some(schema_val) = request.custom_schema.as_ref() {
                serde_json::to_string(schema_val).ok()
            } else if let Some(path) = schema_file {
                std::fs::read_to_string(path).ok()
            } else {
                None
            };
            if let Some(schema_str) = schema_text {
                stdin_parts.push(format!(
                    "REQUIRED JSON SCHEMA (output ONLY a single valid JSON object matching this schema):\n{schema_str}"
                ));
            }
        }
        stdin_parts.push(request.user_prompt.trim().to_string());

        Ok(CliInvocationSpec {
            args,
            stdin_payload: Some(stdin_parts.join("\n\n")),
            extra_env: Vec::new(),
        })
    }

    fn parse_stdout(
        &self,
        stdout: &str,
        stderr: &str,
        structured_json: bool,
    ) -> Result<AiCliResponse, String> {
        let trimmed = stdout.trim();
        let json_slice = extract_outermost_json_object(trimmed).unwrap_or(trimmed);

        if let Ok(envelope) = serde_json::from_str::<Value>(json_slice) {
            if let Some(err_val) = envelope.get("error").filter(|v| !v.is_null()) {
                let detail = err_val
                    .as_str()
                    .or_else(|| err_val.get("message").and_then(Value::as_str))
                    .map(str::to_string)
                    .unwrap_or_else(|| err_val.to_string());
                return Err(enrich_auth_hint(
                    format!("Gemini CLI error: {}", truncate_chars(detail.trim(), 240)),
                    self.auth_help_hint(),
                ));
            }

            let reported_model = envelope
                .get("stats")
                .and_then(|s| s.get("models"))
                .and_then(Value::as_object)
                .and_then(|map| map.keys().next().cloned())
                .or_else(|| {
                    envelope
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });

            if let Some(response_text) = envelope
                .get("response")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let text = if structured_json {
                    extract_outermost_json_object(response_text)
                        .unwrap_or(response_text)
                        .to_string()
                } else {
                    response_text.to_string()
                };
                return Ok(AiCliResponse {
                    text,
                    reported_model,
                });
            }

            // Some builds might return the structured JSON object directly
            if structured_json && envelope.is_object() && envelope.get("response").is_none() {
                return Ok(AiCliResponse {
                    text: json_slice.to_string(),
                    reported_model,
                });
            }

            return Err("Gemini CLI returned an empty response.".to_string());
        }

        if !trimmed.is_empty() {
            let lower = trimmed.to_lowercase();
            if lower.starts_with("error:") || lower.contains("not authenticated") {
                return Err(enrich_auth_hint(
                    format!("Gemini CLI error: {}", truncate_chars(trimmed, 240)),
                    self.auth_help_hint(),
                ));
            }
            let text = if structured_json {
                extract_outermost_json_object(trimmed)
                    .unwrap_or(trimmed)
                    .to_string()
            } else {
                trimmed.to_string()
            };
            return Ok(AiCliResponse {
                text,
                reported_model: None,
            });
        }

        let err_snippet = truncate_chars(stderr.trim(), 240);
        if err_snippet.is_empty() {
            Err("Gemini CLI produced no output.".to_string())
        } else {
            Err(enrich_auth_hint(
                format!("Gemini CLI error: {err_snippet}"),
                self.auth_help_hint(),
            ))
        }
    }

    fn format_cli_error(&self, exit_code: Option<i32>, stdout: &str, stderr: &str) -> String {
        let detail = [stderr.trim(), stdout.trim()]
            .into_iter()
            .find(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 260))
            .unwrap_or_else(|| "no error details returned".to_string());

        let base = match exit_code {
            Some(code) => format!("Gemini CLI exited with code {code}: {detail}"),
            None => format!("Gemini CLI failed: {detail}"),
        };
        enrich_auth_hint(base, self.auth_help_hint())
    }
}

fn enrich_auth_hint(message: String, hint: &str) -> String {
    let lower = message.to_lowercase();
    if lower.contains("not logged in")
        || lower.contains("not logged into")
        || lower.contains("unauthenticated")
        || lower.contains("unauthorized")
        || lower.contains("sign in")
        || lower.contains("token source")
    {
        format!("{message} {hint}")
    } else {
        message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_invocation_omits_project_and_sets_headless_flags() {
        let adapter = &ANTIGRAVITY_CLI_ADAPTER;
        let schema_path = Path::new("/tmp/schema.json");
        let req = AiCliRequest {
            system_prompt: "You are a musicologist.",
            user_prompt: "Analyze Symphony No. 9.",
            structured_json: true,
            include_sections: true,
            custom_schema: None,
            model: Some("gemini-4-hydrogen-low"),
            timeout_secs: 120,
        };

        let spec = adapter
            .build_invocation(&req, Some(schema_path))
            .expect("build invocation");

        assert!(spec.args.iter().any(|a| a == "--output-format"));
        assert!(spec.args.iter().any(|a| a == "json"));
        assert!(spec.args.iter().any(|a| a == "--disable-slash-commands"));
        assert!(spec.args.iter().any(|a| a == "--model"));
        assert!(spec.args.iter().any(|a| a == "gemini-4-hydrogen-low"));
        assert!(spec.args.iter().any(|a| a == "--json-schema"));
        assert!(spec.args.iter().any(|a| a == "--print"));

        // Must never attach or create a project or skip permissions.
        assert!(!spec.args.iter().any(|a| a == "--project"));
        assert!(!spec.args.iter().any(|a| a == "--new-project"));
        assert!(!spec.args.iter().any(|a| a == "--add-dir"));
        assert!(!spec
            .args
            .iter()
            .any(|a| a == "--dangerously-skip-permissions"));
    }

    #[test]
    fn antigravity_parses_structured_output_and_response_fallback() {
        let adapter = &ANTIGRAVITY_CLI_ADAPTER;

        let structured_stdout = json!({
            "conversation_id": "abc-123",
            "status": "SUCCESS",
            "response": "Some prose",
            "structured_output": {
                "title": "Symphony No. 5 in C minor, Op. 67",
                "formAndTonality": "Four movements in C minor to C major.",
                "themes": "Built on the iconic four-note fate motif.",
                "historicalBackground": "Premiered in Vienna in December 1808."
            }
        })
        .to_string();

        let parsed = adapter
            .parse_stdout(&structured_stdout, "", true)
            .expect("structured parse");
        let parsed_val: Value = serde_json::from_str(&parsed.text).expect("valid json");
        assert_eq!(parsed_val["title"], "Symphony No. 5 in C minor, Op. 67");

        let plain_stdout = format!(
            "warning: informational notice\n{}",
            json!({
                "status": "SUCCESS",
                "response": "OK"
            })
        );
        let parsed_plain = adapter
            .parse_stdout(&plain_stdout, "", false)
            .expect("plain parse");
        assert_eq!(parsed_plain.text, "OK");
    }

    #[test]
    fn antigravity_surfaces_auth_hint_on_error_status() {
        let adapter = &ANTIGRAVITY_CLI_ADAPTER;
        let err_stdout = json!({
            "status": "ERROR",
            "error": "You are not logged into Antigravity."
        })
        .to_string();

        let err = adapter
            .parse_stdout(&err_stdout, "", false)
            .expect_err("should fail");
        assert!(err.contains("agy login"));
    }

    #[test]
    fn antigravity_parses_models_tsv_output() {
        let adapter = &ANTIGRAVITY_CLI_ADAPTER;
        let raw = "\
Fetching available models...
gemini-4-neon-high\tGemini Neon (High)
gemini-4-hydrogen-low\tGemini Hydrogen (Low)
gemini-4-hydrogen-low\tDuplicate Should Be Ignored
claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)
";
        let models = adapter.parse_models_stdout(raw);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert_eq!(models[0].display_name, "Gemini Neon (High)");
        assert_eq!(models[1].id, "gemini-4-hydrogen-low");
        assert_eq!(models[2].id, "claude-sonnet-5-5-medium");
    }

    #[test]
    fn extract_outermost_json_object_handles_braces_in_strings() {
        let noisy = "Notice: starting...\n{\"a\": \"hello {world}\", \"b\": {\"c\": 1}}\ntrailing";
        assert_eq!(
            extract_outermost_json_object(noisy),
            Some("{\"a\": \"hello {world}\", \"b\": {\"c\": 1}}")
        );
    }

    #[test]
    fn composition_json_schema_includes_sections_only_when_requested() {
        let concise = build_composition_json_schema(false);
        assert!(concise["properties"]["sections"].is_null());

        let detailed = build_composition_json_schema(true);
        assert!(detailed["properties"]["sections"].is_object());
    }

    #[tokio::test]
    async fn execute_cli_invocation_runs_mock_script_and_cleans_temp_files() {
        let mut cleanup = TempCleanupGuard::new();
        let workdir = create_isolated_workdir(&mut cleanup).expect("workdir");
        let workdir_clone = workdir.clone();

        #[cfg(windows)]
        let script_path = {
            let p = std::env::temp_dir().join(format!(
                "aria-mock-cli-{}-{}.cmd",
                std::process::id(),
                TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::write(&p, "@echo off\r\necho {\"status\":\"SUCCESS\",\"response\":\"OK\"}\r\n")
                .expect("write mock cmd");
            cleanup.track(p.clone());
            p
        };

        #[cfg(unix)]
        let script_path = {
            use std::os::unix::fs::PermissionsExt;
            let p = std::env::temp_dir().join(format!(
                "aria-mock-cli-{}-{}.sh",
                std::process::id(),
                TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::write(
                &p,
                "#!/bin/sh\nprintf '{\"status\":\"SUCCESS\",\"response\":\"OK\"}\\n'\n",
            )
            .expect("write mock sh");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
            cleanup.track(p.clone());
            p
        };

        let spec = CliInvocationSpec {
            args: Vec::new(),
            stdin_payload: None,
            extra_env: Vec::new(),
        };
        let output = execute_cli_invocation(&script_path, &spec, &workdir, Duration::from_secs(10))
            .await
            .expect("run mock cli");
        assert!(output.success);
        let parsed = ANTIGRAVITY_CLI_ADAPTER
            .parse_stdout(&output.stdout, &output.stderr, false)
            .expect("parse mock");
        assert_eq!(parsed.text, "OK");

        drop(cleanup);
        assert!(!workdir_clone.exists());
    }

    #[test]
    fn gemini_invocation_uses_stdin_and_json_output() {
        let adapter = &GEMINI_CLI_ADAPTER;
        let schema = json!({
            "type": "object",
            "properties": { "answer": { "type": "string" } },
            "required": ["answer"]
        });
        let req = AiCliRequest {
            system_prompt: "You are a classical music librarian.",
            user_prompt: "CATALOG...\nFind Beethoven symphonies.",
            structured_json: true,
            include_sections: false,
            custom_schema: Some(schema),
            model: Some("gemini-2.5-flash"),
            timeout_secs: 120,
        };

        let spec = adapter.build_invocation(&req, None).expect("build gemini spec");
        assert!(spec.args.iter().any(|a| a == "--output-format"));
        assert!(spec.args.iter().any(|a| a == "json"));
        assert!(spec.args.iter().any(|a| a == "--model"));
        assert!(spec.args.iter().any(|a| a == "gemini-2.5-flash"));
        assert!(spec.args.iter().any(|a| a == "--prompt"));
        let stdin = spec.stdin_payload.expect("gemini should pipe via stdin");
        assert!(stdin.contains("REQUIRED JSON SCHEMA"));
        assert!(stdin.contains("Find Beethoven symphonies."));
    }

    #[test]
    fn gemini_parses_json_envelope_and_fenced_structured_json() {
        let adapter = &GEMINI_CLI_ADAPTER;
        let stdout = json!({
            "response": "```json\n{\"answer\": \"Found 2 recordings.\", \"matchedAlbumIds\": [\"A1\"]}\n```",
            "stats": {
                "models": {
                    "gemini-2.5-flash": { "api": { "totalRequests": 1 } }
                }
            }
        })
        .to_string();

        let parsed = adapter
            .parse_stdout(&stdout, "", true)
            .expect("parse gemini envelope");
        assert_eq!(parsed.reported_model.as_deref(), Some("gemini-2.5-flash"));
        let val: Value = serde_json::from_str(&parsed.text).expect("valid inner json");
        assert_eq!(val["answer"], "Found 2 recordings.");
        assert_eq!(val["matchedAlbumIds"][0], "A1");
    }

    #[test]
    fn gemini_surfaces_auth_hint_on_error() {
        let adapter = &GEMINI_CLI_ADAPTER;
        let err_stdout = json!({
            "error": { "message": "User is unauthenticated" }
        })
        .to_string();

        let err = adapter
            .parse_stdout(&err_stdout, "", false)
            .expect_err("should fail");
        assert!(err.contains("GEMINI_API_KEY"));
    }
}
