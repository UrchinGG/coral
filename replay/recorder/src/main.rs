use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use replay_recorder::{
    Bot, BotState, Control, Endpoint, Error, Http, Identity, Job, MergeError, Proxy, Segment,
    TimedPacket, Writer, await_approval, merge, request_device_code, sign_in, write_recording,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

mod serve;
mod splitting;
mod vault;

const USAGE: &str = "usage:
  replay-recorder sign-in <account.json> [--proxy socks5://host:port]
  replay-recorder record <account.json> (<replay-id> <output.urp|output.mcpr>)...
      [--proxy socks5://host:port] [--from <seconds>] [--to <seconds>] [--server <host>]
  replay-recorder merge <output.urp|output.mcpr> <piece> <piece>...
  replay-recorder serve [--server <host>]";
const DEFAULT_SERVER: &str = "mc.hypixel.net";
const MINECRAFT_PORT: u16 = 25565;
const OWNER_ONLY: u32 = 0o600;
const MS_PER_SECOND: u32 = 1000;

#[derive(Serialize, Deserialize)]
struct Account {
    refresh_token: String,
}

struct Options {
    positional: Vec<String>,
    proxy: Option<Proxy>,
    from_seconds: u32,
    to_seconds: Option<u32>,
    server: String,
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("{USAGE}")]
    Usage,
    #[error("{0}")]
    Recorder(#[from] Error),
    #[error("recording failed: {0}")]
    Recording(#[from] replay_recorder::Failure),
    #[error("{0} is not a recording: {1:?}")]
    Unreadable(String, replay_file::Error),
    #[error("merging failed: {0}")]
    Merge(#[from] MergeError),
    #[error("the bot stopped: {0:?}")]
    Stopped(BotState),
    #[error("the recorder service stopped: {0}")]
    Serve(serve::Failure),
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(arguments: Vec<String>) -> Result<(), CliError> {
    let options = Options::parse(arguments)?;
    let positional: Vec<&str> = options.positional.iter().map(String::as_str).collect();
    match positional.as_slice() {
        ["sign-in", account] => sign_in_account(Path::new(account), &options).await,
        ["record", account, replays @ ..] if !replays.is_empty() && replays.len() % 2 == 0 => {
            record_replays(Path::new(account), replays, &options).await
        }
        ["merge", output, pieces @ ..] if pieces.len() > 1 => {
            merge_pieces(Path::new(output), pieces, &options.server)
        }
        ["serve"] => serve::serve(options.server.clone())
            .await
            .map_err(CliError::Serve),
        _ => Err(CliError::Usage),
    }
}

async fn sign_in_account(path: &Path, options: &Options) -> Result<(), CliError> {
    let http = Http::new(options.proxy.as_ref())?;
    let code = request_device_code(&http).await?;
    println!(
        "Open {} and enter the code {}",
        code.verification_uri, code.user_code
    );
    let refresh_token = await_approval(&http, &code).await?;
    let session = sign_in(&http, &refresh_token).await?;
    save_account(path, &session.refresh_token)?;
    println!("Signed in as {}", session.identity.name);
    Ok(())
}

async fn record_replays(
    account: &Path,
    replays: &[&str],
    options: &Options,
) -> Result<(), CliError> {
    let http = Http::new(options.proxy.as_ref())?;
    let bot = Bot {
        endpoint: Endpoint {
            host: options.server.clone(),
            port: MINECRAFT_PORT,
        },
        proxy: options.proxy.clone(),
        http: http.clone(),
    };
    let (job_sender, jobs) = mpsc::channel(1);
    let (state, mut states) = watch::channel(BotState::Connecting);
    let running = bot.run(|| identify(&http, account), jobs, state);
    let recording = async {
        for replay in replays.chunks(2) {
            record_replay(&job_sender, replay[0], Path::new(replay[1]), options).await?;
        }
        Ok(())
    };
    let reporting = async {
        while states.changed().await.is_ok() {
            eprintln!("{:?}", *states.borrow_and_update());
        }
        CliError::Stopped(states.borrow().clone())
    };
    tokio::select! {
        result = recording => result,
        (_, stopped) = async { tokio::join!(running, reporting) } => Err(stopped),
    }
}

async fn identify(http: &Http, account: &Path) -> Result<Identity, Error> {
    let session = sign_in(http, &load_account(account)?.refresh_token).await?;
    save_account(account, &session.refresh_token)?;
    Ok(session.identity)
}

async fn record_replay(
    jobs: &mpsc::Sender<Job>,
    replay_id: &str,
    output: &Path,
    options: &Options,
) -> Result<(), CliError> {
    let segment = Segment {
        replay_id: replay_id.to_owned(),
        start_ms: options.from_seconds * MS_PER_SECOND,
        end_ms: options.to_seconds.map(|seconds| seconds * MS_PER_SECOND),
    };
    let (done, finished) = oneshot::channel();
    let job = Job {
        segment,
        control: Control::unattended(),
        done,
    };
    let _ = jobs.send(job).await;
    let Ok(recording) = finished.await else {
        return std::future::pending().await;
    };
    write_recording(output, &recording.packets, &options.server)?;
    println!(
        "Saved {} packets to {}",
        recording.packets.len(),
        output.display()
    );
    if let Some(coverage) = recording.coverage {
        println!(
            "Covered {} ms to {} ms of {} ms",
            coverage.start_clock_ms, coverage.end_clock_ms, coverage.duration_ms
        );
    }
    recording
        .failure
        .map_or(Ok(()), |failure| Err(failure.into()))
}

fn merge_pieces(output: &Path, pieces: &[&str], server: &str) -> Result<(), CliError> {
    let pieces: Result<Vec<_>, _> = pieces.iter().map(|path| read_piece(path)).collect();
    let merged = merge(pieces?)?;
    write_recording(output, &merged.packets, server)?;
    for seam in &merged.seams {
        println!(
            "Joined at {} ms: offset {} ms, {} samples, mean distance {:?}",
            seam.at_ms, seam.offset_ms, seam.samples, seam.position_error
        );
    }
    println!(
        "Saved {} packets to {}",
        merged.packets.len(),
        output.display()
    );
    Ok(())
}

fn read_piece(path: &str) -> Result<Vec<TimedPacket>, CliError> {
    let recording = replay_file::Recording::open(&fs::read(path).map_err(Error::from)?)
        .map_err(|error| CliError::Unreadable(path.to_owned(), error))?;
    let packets = recording.packets().map(|packet| TimedPacket {
        time_ms: packet.time,
        data: Writer::packet(packet.id).bytes(packet.body).finish(),
    });
    Ok(packets.collect())
}

fn load_account(path: &Path) -> Result<Account, Error> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn save_account(path: &Path, refresh_token: &str) -> Result<(), Error> {
    let account = Account {
        refresh_token: refresh_token.to_owned(),
    };
    let temporary = PathBuf::from(format!("{}.tmp", path.display()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(OWNER_ONLY)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec(&account)?)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

impl Options {
    fn parse(arguments: Vec<String>) -> Result<Options, CliError> {
        let mut options = Options {
            positional: Vec::new(),
            proxy: None,
            from_seconds: 0,
            to_seconds: None,
            server: DEFAULT_SERVER.to_owned(),
        };
        let mut arguments = arguments.into_iter();
        while let Some(argument) = arguments.next() {
            let mut value = || arguments.next().ok_or(CliError::Usage);
            match argument.as_str() {
                "--proxy" => options.proxy = Some(value()?.parse()?),
                "--from" => options.from_seconds = value()?.parse().map_err(|_| CliError::Usage)?,
                "--to" => {
                    options.to_seconds = Some(value()?.parse().map_err(|_| CliError::Usage)?);
                }
                "--server" => options.server = value()?,
                _ => options.positional.push(argument),
            }
        }
        Ok(options)
    }
}
