//! How a running agent asks for another one.
//!
//! The `run_agent` and `run_flow` tools live in a process started by the CLI,
//! which must not run the agent itself: only the main process can show what happens and ask the
//! user for permission. So it passes the call on, over a local connection. A
//! file in the folder of the run says where to connect, and holds a password
//! so that nobody else can.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use staffetta_tools::Work;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

/// Longest call accepted.
const MAX_CALL: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Address {
    port: u16,
    password: String,
}

#[derive(Serialize, Deserialize)]
struct Asked {
    password: String,
    work: Work,
    name: String,
    request: String,
}

/// A request to run another agent or a flow.
#[derive(Debug)]
pub(crate) struct Call {
    pub work: Work,
    pub name: String,
    pub request: String,
    /// Takes the answer, or why there is none.
    pub reply: oneshot::Sender<Result<String, String>>,
}

/// Receives the calls of one run.
#[derive(Debug)]
pub(crate) struct Desk {
    /// Shared so that waiting for a call does not borrow the whole run.
    calls: Arc<Mutex<mpsc::Receiver<Call>>>,
    file: PathBuf,
    listener: JoinHandle<()>,
}

pub(crate) fn address_file(run_folder: &Path) -> PathBuf {
    run_folder.join("desk.json")
}

impl Desk {
    pub async fn open(run_folder: &Path) -> io::Result<Self> {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut secret = [0; 32];
        getrandom::fill(&mut secret).map_err(io::Error::other)?;
        let address = Address {
            port: listener.local_addr()?.port(),
            password: secret.iter().map(|byte| format!("{byte:02x}")).collect(),
        };
        let file = address_file(run_folder);
        write_private(&file, &serde_json::to_vec(&address)?)?;
        let (sender, calls) = mpsc::channel(8);
        let listener = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(receive(stream, address.password.clone(), sender.clone()));
            }
        });
        Ok(Self {
            calls: Arc::new(Mutex::new(calls)),
            file,
            listener,
        })
    }

    pub fn calls(&self) -> Arc<Mutex<mpsc::Receiver<Call>>> {
        self.calls.clone()
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.listener.abort();
        let _ = fs::remove_file(&self.file);
    }
}

async fn receive(stream: tokio::net::TcpStream, password: String, calls: mpsc::Sender<Call>) {
    let (input, mut output) = stream.into_split();
    let mut line = String::new();
    let mut input = tokio::io::BufReader::new(input.take(MAX_CALL));
    if input.read_line(&mut line).await.is_err() {
        return;
    }
    let Ok(asked) = serde_json::from_str::<Asked>(&line) else {
        return;
    };
    if asked.password != password {
        return;
    }
    let (reply, answer) = oneshot::channel();
    let call = Call {
        work: asked.work,
        name: asked.name,
        request: asked.request,
        reply,
    };
    if calls.send(call).await.is_err() {
        return;
    }
    let answer = answer
        .await
        .unwrap_or_else(|_| Err("the run is over".to_owned()));
    let mut answer = serde_json::to_vec(&answer).expect("text can be written as JSON");
    answer.push(b'\n');
    let _ = output.write_all(&answer).await;
}

/// Asks the main process to run something, and waits for its answer.
pub fn ask(address_file: &Path, work: Work, name: &str, request: &str) -> Result<String, String> {
    let talk = || -> io::Result<Result<String, String>> {
        let address: Address = serde_json::from_slice(&fs::read(address_file)?)?;
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, address.port))?;
        let mut line = serde_json::to_vec(&Asked {
            password: address.password,
            work,
            name: name.to_owned(),
            request: request.to_owned(),
        })?;
        line.push(b'\n');
        stream.write_all(&line)?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer)?;
        Ok(serde_json::from_str(&answer)?)
    };
    talk().unwrap_or_else(|error| Err(format!("Staffetta did not answer: {error}")))
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_call_gets_its_answer() {
        let dir = tempfile::tempdir().unwrap();
        let desk = Desk::open(dir.path()).await.unwrap();
        let file = address_file(dir.path());
        let asking = tokio::task::spawn_blocking({
            let file = file.clone();
            move || ask(&file, Work::Agent, "explorer", "find\nit")
        });
        let call = desk.calls().lock().await.recv().await.unwrap();
        assert_eq!(
            (call.name.as_str(), call.request.as_str()),
            ("explorer", "find\nit")
        );
        call.reply.send(Ok("here".to_owned())).unwrap();
        assert_eq!(asking.await.unwrap(), Ok("here".to_owned()));
        drop(desk);
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn a_wrong_password_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let _desk = Desk::open(dir.path()).await.unwrap();
        let file = address_file(dir.path());
        let mut address: Address = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        address.password = "guess".to_owned();
        fs::write(&file, serde_json::to_vec(&address).unwrap()).unwrap();
        let asked = tokio::task::spawn_blocking(move || ask(&file, Work::Agent, "explorer", "x"));
        assert!(asked.await.unwrap().is_err());
    }
}
