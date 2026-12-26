//! Bounded child process I/O for kernel tools and the local service manager.
use anyhow::{Context, Result, ensure};
use std::{
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}
impl Output {
    pub fn success(self) -> Result<String> {
        ensure!(
            self.status.success(),
            "{}",
            if !self.stderr.trim().is_empty() {
                self.stderr.trim().to_owned()
            } else if !self.stdout.trim().is_empty() {
                self.stdout.trim().to_owned()
            } else {
                self.status.to_string()
            }
        );
        Ok(self.stdout)
    }
}

async fn read_pipe(stream: impl AsyncRead + Unpin, limit: usize) -> Result<String> {
    let mut data = Vec::new();
    stream.take(limit as u64 + 1).read_to_end(&mut data).await?;
    ensure!(data.len() <= limit, "子进程输出超过上限");
    Ok(String::from_utf8_lossy(&data).into_owned())
}

pub async fn run(
    command: &mut Command,
    input: Option<&[u8]>,
    deadline: Duration,
    limit: usize,
) -> Result<Output> {
    let mut child = command
        .kill_on_drop(true)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take().context("stdout pipe unavailable")?;
    let stderr = child.stderr.take().context("stderr pipe unavailable")?;
    let write = async move {
        if let (Some(data), Some(mut pipe)) = (input, stdin.take()) {
            pipe.write_all(data).await?;
            pipe.shutdown().await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    timeout(deadline, async {
        let (_, stdout, stderr, status) = tokio::try_join!(
            write,
            read_pipe(stdout, limit),
            read_pipe(stderr, limit),
            async { Ok::<_, anyhow::Error>(child.wait().await?) }
        )?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    })
    .await
    .context("TASK_TIMEOUT: 子进程执行超时")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stdin_output_and_deadline_are_bounded() {
        let out = run(
            &mut Command::new("cat"),
            Some(b"ok"),
            Duration::from_secs(2),
            2,
        )
        .await
        .unwrap();
        assert_eq!(out.success().unwrap(), "ok");
        assert!(
            run(
                &mut Command::new("cat"),
                Some(b"overflow"),
                Duration::from_secs(2),
                2
            )
            .await
            .is_err()
        );
        assert!(
            run(
                Command::new("sleep").arg("10"),
                None,
                Duration::from_millis(10),
                128
            )
            .await
            .is_err()
        );
    }
}
