use contracts::LogLevel;

/// Parsed command-line options plus any deferred warnings to log once the
/// logging sink has been initialized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliOptions {
    pub log_level: Option<LogLevel>,
    pub warnings: Vec<String>,
}

fn parse_log_level_value(raw: &str) -> Option<LogLevel> {
    match raw.to_ascii_lowercase().as_str() {
        "error" => Some(LogLevel::Error),
        "warn" => Some(LogLevel::Warn),
        "info" => Some(LogLevel::Info),
        "debug" => Some(LogLevel::Debug),
        "trace" => Some(LogLevel::Trace),
        _ => None,
    }
}

/// Parses supported CLI arguments (excluding `argv[0]`).
///
/// Only `--log-level <error|warn|info|debug|trace>` (and `--log-level=<value>`)
/// is recognized (case-insensitive). Invalid or missing values are ignored and
/// recorded as warnings; all other arguments are silently ignored.
pub fn parse_cli_args<I, S>(args: I) -> CliOptions
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut options = CliOptions::default();
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        let arg = arg.as_ref();
        if arg == "--log-level" {
            match iter.next() {
                Some(raw) => {
                    let value = raw.as_ref();
                    if let Some(level) = parse_log_level_value(value) {
                        options.log_level = Some(level);
                    } else {
                        options.warnings.push(format!(
                            "ignoring invalid --log-level value '{value}'; expected one of error|warn|info|debug|trace"
                        ));
                    }
                }
                None => {
                    options.warnings.push(
                        "ignoring --log-level without a value; expected one of error|warn|info|debug|trace".to_owned(),
                    );
                }
            }
        } else if let Some(value) = arg.strip_prefix("--log-level=") {
            if let Some(level) = parse_log_level_value(value) {
                options.log_level = Some(level);
            } else {
                options.warnings.push(format!(
                    "ignoring invalid --log-level value '{value}'; expected one of error|warn|info|debug|trace"
                ));
            }
        }
    }

    options
}
