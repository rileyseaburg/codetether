//! Keep environment-backed credentials out of CLI help rendered by task Jobs.
use std::{
    ffi::{OsStr, OsString},
    process::{Command, ExitCode},
};

fn command(
    binary: &OsStr,
    args: Vec<OsString>,
    environment: impl IntoIterator<Item = (OsString, OsString)>,
) -> Command {
    let help = args.iter().any(|arg| arg == "--help" || arg == "-h");
    let mut command = Command::new(binary);
    command.args(args).env_clear();
    for (name, value) in environment {
        let upper = name.to_string_lossy().to_uppercase();
        if help
            && ["TOKEN", "SECRET", "PASSWORD", "API_KEY"]
                .iter()
                .any(|part| upper.contains(part))
        {
            continue;
        }
        command.env(name, value);
    }
    command
}

fn main() -> ExitCode {
    let mut child = command(
        OsStr::new("/usr/local/bin/codetether"),
        std::env::args_os().skip(1).collect(),
        std::env::vars_os(),
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let _error = child.exec();
        eprintln!("codetether-safe-help: unable to execute CodeTether");
        ExitCode::FAILURE
    }
    #[cfg(not(unix))]
    {
        match child.status() {
            Ok(status) => ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8),
            Err(_) => {
                eprintln!("codetether-safe-help: unable to execute CodeTether");
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn environment() -> Vec<(OsString, OsString)> {
        [
            ("CODETETHER_TOKEN", "secret-token"),
            ("mixed_Secret", "secret-value"),
            ("PASSWORD", "secret-password"),
            ("provider_api_key", "secret-key"),
            ("ſecret", "unicode-secret"),
            ("MODEL", "safe-model"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
    }
    #[test]
    fn help_scrubs_credentials_at_any_argument_position() {
        for flag in ["--help", "-h"] {
            let child = command(
                OsStr::new("unused"),
                vec!["worker".into(), flag.into()],
                environment(),
            );
            let kept: Vec<_> = child
                .get_envs()
                .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v.to_owned())))
                .collect();
            assert_eq!(
                kept,
                vec![(OsString::from("MODEL"), OsString::from("safe-model"))]
            );
        }
    }
    #[test]
    fn normal_execution_preserves_environment_and_arguments() {
        let args: Vec<OsString> = vec![
            "worker".into(),
            "--helpful".into(),
            "argument with spaces".into(),
        ];
        let child = command(OsStr::new("unused"), args.clone(), environment());
        assert_eq!(
            child.get_args().collect::<Vec<_>>(),
            args.iter().map(OsString::as_os_str).collect::<Vec<_>>()
        );
        assert_eq!(child.get_envs().count(), environment().len());
    }
    #[cfg(unix)]
    #[test]
    fn child_receives_filtered_values_and_preserves_exit_status() {
        let args=vec!["-c".into(),"test \"$MODEL\" = safe-model && test -z \"$CODETETHER_TOKEN$PASSWORD$provider_api_key\"; result=$?; if [ $result -eq 0 ]; then exit 42; else exit 1; fi".into(),"--help".into()];
        let status = command(OsStr::new("/bin/sh"), args, environment())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(42));
    }
    #[cfg(unix)]
    #[test]
    fn non_utf8_arguments_are_not_reencoded() {
        use std::os::unix::ffi::OsStringExt;
        let arg = OsString::from_vec(vec![b'x', 0xff]);
        let child = command(OsStr::new("unused"), vec![arg.clone()], environment());
        assert_eq!(child.get_args().next(), Some(arg.as_os_str()));
    }
}
