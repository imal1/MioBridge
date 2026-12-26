mod command;
use command::{execute, localize, parse::parse};
use serde_json::json;
use std::{env, process::ExitCode};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let error = localize("Error", "错误");
    let arguments = match parse(&words) {
        Ok(v) => v,
        Err(e) => {
            let hint = localize(
                "Run \"miobridge --help\" for usage.",
                "运行 miobridge --help 查看用法。",
            );
            eprintln!("{error}: {e}\n{hint}");
            return ExitCode::from(2);
        }
    };
    let structured = arguments.structured_error();
    match execute(arguments).await {
        Ok(outcome) => {
            if !outcome.message.is_empty() {
                println!("{}", outcome.message);
            }
            if outcome.success {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            if structured {
                println!("{}", json!({"success":false,"error":format!("{e:#}")}));
            } else {
                eprintln!("{error}: {e:#}");
            }
            ExitCode::FAILURE
        }
    }
}
