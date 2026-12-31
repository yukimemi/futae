//! `futae --serve`: the file manager without a window, for editors such as Neovim.
//!
//! One JSON object per line. Requests have an `id` and a `method`, and each gets a reply with that
//! `id` and either a `result` or an `error`. File operations are only queued by their request; how
//! they went comes later, as a `finished` event with the `request` it is about. Its `moved` has
//! pairs of old and new paths, to be followed in their order. End of input cancels what is running and exits.

use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::{BufRead, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    config::Config,
    jobs::{Event, Queue},
    names,
    ops::{self, Conflict, Job, Mode, Undo},
    pane::ListOptions,
    tree,
};

/// Goes up when an older client can no longer work with it.
const PROTOCOL: u32 = 1;

#[derive(Deserialize)]
struct Request {
    id: u64,
    #[serde(flatten)]
    call: Call,
}

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
enum Call {
    Hello,
    /// `root` and a row's `path` are null when they aren't valid Unicode, since JSON can't carry
    /// them exactly.
    Tree {
        root: PathBuf,
        #[serde(default)]
        open: Vec<PathBuf>,
        reveal: Option<PathBuf>,
        #[serde(default)]
        hidden: bool,
    },
    /// A trailing `/` makes it a directory.
    Create {
        dir: PathBuf,
        name: String,
    },
    Rename {
        from: PathBuf,
        name: String,
    },
    /// All in one job, and one `undo`. Names can be swapped, and a directory renamed together
    /// with what is in it. `from` is always the path before any of the renames.
    RenameAll {
        renames: Vec<NewName>,
    },
    Trash {
        paths: Vec<PathBuf>,
    },
    /// Without `conflict` nothing happens if names are taken; the reply lists them.
    Transfer {
        mode: Mode,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        conflict: Option<Conflict>,
    },
    Undo,
    Cancel,
}

#[derive(Deserialize)]
struct NewName {
    from: PathBuf,
    name: String,
}

enum Answer {
    Value(Value),
    /// To be queued.
    Job(Job),
}

struct State {
    /// `None` once the input has ended.
    jobs: Option<Queue>,
    /// The requests the jobs in the queue came from.
    requests: VecDeque<u64>,
    undo: Vec<Undo>,
}

struct Server<W> {
    config: Config,
    state: Mutex<State>,
    output: Mutex<W>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn run(config: Config, input: impl BufRead, output: impl Write + Send + 'static) -> Result<()> {
    let (jobs, worker, events) = Queue::new();
    let server = Arc::new(Server {
        config,
        state: Mutex::new(State {
            jobs: Some(jobs),
            requests: VecDeque::new(),
            undo: Vec::new(),
        }),
        output: Mutex::new(output),
    });
    let worker = thread::Builder::new()
        .name("jobs".into())
        .spawn(move || pollster::block_on(worker.run()))?;
    let reporter = thread::Builder::new().name("events".into()).spawn({
        let server = server.clone();
        move || {
            while let Ok(event) = events.recv_blocking() {
                server.report(event);
            }
        }
    })?;

    let mut input = input;
    let mut line = Vec::new();
    let read = loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => break Ok(()),
            Ok(_) => {}
            Err(error) => break Err(error),
        }
        // Not UTF-8 is a bad request like any other.
        match serde_json::from_slice::<Request>(&line) {
            // Reading directories can take long, and must not hold up a `cancel`.
            Ok(Request { id, call })
                if matches!(
                    call,
                    Call::Tree { .. } | Call::Transfer { .. } | Call::RenameAll { .. }
                ) =>
            {
                let server = server.clone();
                thread::spawn(move || server.answer(id, call));
            }
            Ok(Request { id, call }) => server.answer(id, call),
            Err(error) => {
                let id = serde_json::from_slice::<Value>(&line)
                    .ok()
                    .and_then(|request| request["id"].as_u64());
                server.send(json!({ "id": id, "error": format!("bad request: {error}") }));
            }
        }
    };

    // A directory still being read is not waited for: it may never return, and queues nothing now.
    // A cancelled copy still has to clean up after itself.
    if let Some(jobs) = lock(&server.state).jobs.take() {
        jobs.cancel_all();
    }
    worker.join().ok();
    reporter.join().ok();
    Ok(read?)
}

/// Renames are ordered and undone by which path is inside which, as spelled. That holds as long as
/// there is no link anywhere below the directory they have in common.
fn check_links(paths: &[PathBuf]) -> Result<()> {
    let dirs: HashSet<&Path> = paths.iter().filter_map(|path| path.parent()).collect();
    let Some(mut common) = dirs.iter().next().copied() else {
        return Ok(());
    };
    while !dirs.iter().all(|dir| dir.starts_with(common)) {
        common = common
            .parent()
            .context("nothing renamed: the files have no directory in common")?;
    }
    let real = |dir: &Path| {
        fs::canonicalize(dir).with_context(|| format!("nothing renamed: {}", dir.display()))
    };
    let real_common = real(common)?;
    for dir in dirs {
        let expected = real_common.join(dir.strip_prefix(common)?);
        let (found, expected) = (names::key(&real(dir)?), names::key(&expected));
        // As paths, since joining nothing leaves a separator at the end.
        if Path::new(&found) != Path::new(&expected) {
            anyhow::bail!(
                "nothing renamed: {} is reached through a link; rename what is in it separately",
                dir.display()
            );
        }
    }
    Ok(())
}

/// Also turns the `/` that editors use on Windows into `\\`.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.into())
}

impl<W: Write> Server<W> {
    fn send(&self, message: Value) {
        let mut output = lock(&self.output);
        // Fails only when the client is gone, and then the input ends as well.
        writeln!(output, "{message}")
            .and_then(|()| output.flush())
            .ok();
    }

    fn answer(&self, id: u64, call: Call) {
        let (result, job) = match self.call(call) {
            Ok(Answer::Value(result)) => (result, None),
            Ok(Answer::Job(job)) => (json!({ "queued": true, "label": job.label() }), Some(job)),
            Err(error) => {
                return self.send(json!({ "id": id, "error": format!("{error:#}") }));
            }
        };
        // Held until the job is queued, so that the reply comes before anything about the job.
        let mut state = lock(&self.state);
        if job.is_some() && state.jobs.is_none() {
            return self.send(json!({ "id": id, "error": "shutting down" }));
        }
        self.send(json!({ "id": id, "result": result }));
        if let (Some(job), Some(jobs)) = (job, &mut state.jobs) {
            jobs.push(job);
            state.requests.push_back(id);
        }
    }

    fn call(&self, call: Call) -> Result<Answer> {
        let job = match call {
            Call::Hello => {
                return Ok(Answer::Value(json!({
                    "protocol": PROTOCOL,
                    "version": env!("CARGO_PKG_VERSION"),
                    "hidden": self.config.show_hidden,
                    "confirm_trash": self.config.confirm_trash,
                })));
            }
            Call::Tree {
                root,
                open,
                reveal,
                hidden,
            } => {
                return self
                    .tree(&root, &open, reveal.as_deref(), hidden)
                    .map(Answer::Value);
            }
            Call::Create { dir, name } => ops::create(&dir, &name, false)?,
            Call::Rename { from, name } => match ops::rename(&from, &name)? {
                Some(job) => job,
                None => return Ok(Answer::Value(json!({ "queued": false }))),
            },
            Call::RenameAll { renames } => {
                let (paths, names): (Vec<_>, Vec<_>) = renames
                    .into_iter()
                    .map(|rename| (absolute(&rename.from), rename.name))
                    .unzip();
                // Two spellings of a path would hide that one is inside the other.
                if let Some(path) = paths
                    .iter()
                    .find(|path| path.components().any(|part| part == Component::ParentDir))
                {
                    anyhow::bail!("nothing renamed: {} has a `..`", path.display());
                }
                check_links(&paths)?;
                let renames = names::plan_names(&paths, &names).map_err(anyhow::Error::msg)?;
                if renames.is_empty() {
                    return Ok(Answer::Value(json!({ "queued": false })));
                }
                Job::RenameAll(renames)
            }
            Call::Trash { paths } => Job::Trash(paths),
            Call::Transfer {
                mode,
                sources,
                dest,
                conflict,
            } => {
                if conflict.is_none() {
                    let taken = ops::taken(&sources, &dest);
                    if !taken.is_empty() {
                        return Ok(Answer::Value(json!({ "queued": false, "taken": taken })));
                    }
                }
                Job::Transfer {
                    mode,
                    sources,
                    dest,
                    conflict: conflict.unwrap_or(Conflict::Skip),
                }
            }
            Call::Undo => match lock(&self.state).undo.pop() {
                Some(undo) => Job::Undo(undo),
                None => return Ok(Answer::Value(json!({ "queued": false }))),
            },
            Call::Cancel => {
                let state = lock(&self.state);
                let cancelled = state.jobs.as_ref().is_some_and(Queue::cancel_current);
                return Ok(Answer::Value(json!({ "cancelled": cancelled })));
            }
        };
        Ok(Answer::Job(job))
    }

    fn tree(
        &self,
        root: &Path,
        open: &[PathBuf],
        reveal: Option<&Path>,
        hidden: bool,
    ) -> Result<Value> {
        let root = absolute(root);
        let open: HashSet<PathBuf> = open.iter().map(|path| absolute(path)).collect();
        let reveal = reveal.map(absolute);
        let options = ListOptions {
            hidden,
            sort: self.config.sort,
            reverse: false,
        };
        let rows = tree::rows(&root, &open, reveal.as_deref(), options)?;
        let cursor = reveal.and_then(|path| rows.iter().position(|row| row.entry.path == path));
        let rows: Vec<Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "name": &*row.entry.name,
                    "path": row.entry.path.to_str(),
                    "depth": row.depth,
                    "dir": row.entry.is_dir,
                    "open": row.open,
                    "error": row.error,
                })
            })
            .collect();
        Ok(json!({ "root": root.to_str(), "rows": rows, "cursor": cursor }))
    }

    fn report(&self, event: Event) {
        let message = match event {
            Event::Progress(progress) => json!({
                "event": "progress",
                "done": progress.done,
                "total": progress.total,
                "current": progress.current,
            }),
            Event::Finished(report) => {
                let mut state = lock(&self.state);
                if let Some(jobs) = &mut state.jobs {
                    jobs.finished();
                }
                state.undo.extend(report.undo);
                let moved: Vec<_> = report
                    .moved
                    .iter()
                    .filter_map(|(from, to)| Some([from.to_str()?, to.to_str()?]))
                    .collect();
                json!({
                    "event": "finished",
                    "request": state.requests.pop_front(),
                    "label": report.label,
                    "done": report.done,
                    "total": report.total,
                    "errors": report.errors,
                    "cancelled": report.cancelled,
                    "moved": moved,
                    "focus": report.focus.as_deref().and_then(Path::to_str),
                })
            }
        };
        self.send(message);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{self, BufReader, PipeReader, PipeWriter},
    };

    use super::*;

    struct Client {
        input: Option<PipeWriter>,
        output: BufReader<PipeReader>,
        server: Option<thread::JoinHandle<Result<()>>>,
        id: u64,
    }

    impl Client {
        fn start() -> Self {
            let (from_client, input) = io::pipe().unwrap();
            let (output, to_client) = io::pipe().unwrap();
            let server = thread::spawn(move || {
                run(Config::default(), BufReader::new(from_client), to_client)
            });
            Self {
                input: Some(input),
                output: BufReader::new(output),
                server: Some(server),
                id: 0,
            }
        }

        fn next(&mut self) -> Value {
            let mut line = String::new();
            self.output.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn call(&mut self, method: &str, mut params: Value) -> Value {
            self.id += 1;
            params["id"] = self.id.into();
            params["method"] = method.into();
            writeln!(self.input.as_ref().unwrap(), "{params}").unwrap();
            loop {
                let reply = self.next();
                if reply["id"] == self.id {
                    return reply;
                }
            }
        }

        fn finished(&mut self) -> Value {
            loop {
                let event = self.next();
                if event["event"] == "finished" {
                    return event;
                }
            }
        }

        fn stop(mut self) {
            drop(self.input.take());
            self.server.take().unwrap().join().unwrap().unwrap();
        }
    }

    fn undone(moved: &Value) -> Value {
        let moved = moved.as_array().unwrap().iter().rev();
        moved.map(|pair| json!([pair[1], pair[0]])).collect()
    }

    #[test]
    fn a_client_can_browse_and_change_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("sub/資料")).unwrap();
        fs::write(root.join("sub/資料/議事録.txt"), "x").unwrap();
        let mut client = Client::start();
        assert_eq!(client.call("hello", json!({}))["result"]["protocol"], 1);

        // As Neovim spells paths on Windows.
        let slashes = |path: PathBuf| path.to_string_lossy().replace('\\', "/");
        let file = slashes(root.join("sub/資料/議事録.txt"));
        let tree = client.call(
            "tree",
            json!({ "root": slashes(root.into()), "reveal": file }),
        );
        let rows = tree["result"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "{tree}");
        assert_eq!(tree["result"]["cursor"], 2);
        assert_eq!(
            (&rows[2]["name"], &rows[2]["depth"]),
            (&json!("議事録.txt"), &json!(2))
        );

        client.call("create", json!({ "dir": root, "name": "new/" }));
        assert_eq!(client.finished()["errors"], json!([]));
        assert!(root.join("new").is_dir());
        client.call(
            "rename",
            json!({ "from": root.join("new"), "name": "名前" }),
        );
        let finished = client.finished();
        assert_eq!(
            (&finished["done"], &finished["request"]),
            (&json!(1), &json!(4))
        );
        assert!(root.join("名前").is_dir());
        client.call("undo", json!({}));
        client.finished();
        assert!(root.join("new").is_dir());

        let all = json!([
            { "from": slashes(root.join("sub")), "name": "new" },
            { "from": slashes(root.join("new")), "name": "sub" },
            { "from": slashes(root.join("sub/資料")), "name": "子" },
        ]);
        client.call("rename_all", json!({ "renames": all }));
        let finished = client.finished();
        assert_eq!(finished["errors"], json!([]));
        assert_eq!(finished["done"], 3);
        assert!(finished["moved"].is_array());
        assert!(root.join("new/子/議事録.txt").exists());
        client.call("undo", json!({}));
        assert_eq!(client.finished()["moved"], undone(&finished["moved"]));
        assert!(root.join("sub/資料/議事録.txt").exists());

        // A taken name is reported, and nothing is copied until the client has decided.
        fs::write(root.join("new/議事録.txt"), "old").unwrap();
        let copy = json!({ "mode": "copy", "sources": [file], "dest": root.join("new") });
        let reply = client.call("transfer", copy.clone());
        assert_eq!(reply["result"]["taken"], json!(["議事録.txt"]));
        let mut both = copy;
        both["conflict"] = "keep_both".into();
        client.call("transfer", both);
        client.finished();
        assert_eq!(fs::read(root.join("new/議事録 (1).txt")).unwrap(), b"x");
        assert_eq!(fs::read(root.join("new/議事録.txt")).unwrap(), b"old");
        client.stop();
    }

    #[test]
    fn mistakes_are_answered_and_the_server_goes_on() {
        let temp = tempfile::tempdir().unwrap();
        let mut client = Client::start();
        for (method, params) in [
            ("nope", json!({})),
            ("tree", json!({ "root": temp.path().join("gone") })),
            ("create", json!({ "dir": temp.path(), "name": "a/b" })),
            (
                "rename",
                json!({ "from": temp.path().join("a"), "name": ".." }),
            ),
            (
                "rename_all",
                json!({ "renames": [
                    { "from": temp.path().join("a"), "name": "x" },
                    { "from": temp.path().join("b"), "name": "x" },
                ] }),
            ),
        ] {
            let reply = client.call(method, params);
            assert!(reply["error"].is_string(), "{method}: {reply}");
        }
        // Not UTF-8.
        client
            .input
            .as_ref()
            .unwrap()
            .write_all(b"{\"id\":9,\xff}\n")
            .unwrap();
        assert!(client.next()["error"].is_string());
        assert_eq!(client.call("undo", json!({}))["result"]["queued"], false);
        client.stop();
    }

    #[test]
    fn rename_all_doesnt_mix_what_is_behind_a_link_with_the_rest() {
        let temp = tempfile::tempdir().unwrap();
        let path = |name: &str| temp.path().join(name);
        fs::create_dir_all(path("deep/a")).unwrap();
        fs::write(path("deep/a/x"), "").unwrap();
        fs::write(path("deep/a/z"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("deep/a", path("link")).unwrap();
        // A junction needs no privilege.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(path("link"))
                .arg(path("deep").join("a"))
                .output()
                .unwrap()
                .status
                .success()
        );
        let mut client = Client::start();
        for other in ["deep/a", "link"] {
            let reply = client.call(
                "rename_all",
                json!({ "renames": [
                    { "from": path(other), "name": "b" },
                    { "from": path("link/x"), "name": "y" },
                ] }),
            );
            assert!(reply["error"].is_string(), "{reply}");
        }
        assert!(path("deep/a/x").exists());
        let reply = client.call(
            "rename_all",
            json!({ "renames": [
                { "from": path("link/z"), "name": "x" },
                { "from": path("link/x"), "name": "z" },
            ] }),
        );
        assert_eq!(reply["result"]["queued"], true, "{reply}");
        client.finished();
        assert_eq!(client.call("undo", json!({}))["result"]["queued"], true);
        assert_eq!(client.finished()["errors"], json!([]));
        client.stop();
    }
}
