//! Updates of an index that is linked with another repository, while a second
//! session of Mori keeps querying it.

use super::{index_tools_test::project, *};
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

/// A service with the route `/api/{own}` that calls `/api/{other}`.
fn service(own: &str, other: &str) -> String {
    format!(
        "import requests\nfrom flask import Flask\napp = Flask(__name__)\n\n\n@app.route('/api/{own}')\ndef {own}():\n    return '1'\n\n\ndef ask_{other}():\n    return requests.get('http://{other}/api/{other}')\n"
    )
}

#[test]
fn linked_index_can_be_updated_while_a_session_queries_it() {
    const UPDATES: usize = 6;
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |cache| {
        let folder = TempDir::new();
        let [shop, till] = ["shop", "till"].map(|name| folder.0.join(name));
        for (root, own, other) in
            [(&shop, "shop", "till"), (&till, "till", "shop")]
        {
            fs::create_dir_all(root).unwrap();
            fs::write(root.join("app.py"), service(own, other)).unwrap();
        }
        let server = Server::new();
        let run = |args: Value| {
            let reply = server.call("index_repository", args);
            inner(&reply)["status"]
                .as_str()
                .map(str::to_owned)
                .ok_or(reply)
        };
        for root in [&shop, &till] {
            assert_eq!(run(json!({"repo_path":root})).unwrap(), "indexed");
        }
        let (name, other) = (project(&shop), project(&till));
        let linked = json!({"repo_path":shop,"mode":"cross-repo-intelligence","target_projects":[other]});
        assert_eq!(run(linked).unwrap(), "success");

        let (stop, answers) = (AtomicBool::new(false), AtomicUsize::new(0));
        let database = cache.join(format!("{name}.db"));
        let failed = thread::scope(|scope| {
            scope.spawn(|| {
                let session = Server::new();
                while !stop.load(Ordering::Relaxed) {
                    let reply = session.call(
                        "query_graph",
                        json!({"project":name,"query":"MATCH (a)-[r]->(b) RETURN a.name, b.name"}),
                    );
                    // The main thread reports a query that was refused.
                    if reply.contains("shop") {
                        answers.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
            let mut failed = Vec::new();
            for update in 0..UPDATES {
                let before = answers.load(Ordering::Relaxed);
                let start = Instant::now();
                while answers.load(Ordering::Relaxed) == before {
                    if start.elapsed() > Duration::from_secs(20) {
                        failed.push(format!("{update}: no answer to a query"));
                        break;
                    }
                    thread::yield_now();
                }
                // Byte 18 of the file is 2 in WAL mode.
                if fs::read(&database).unwrap()[18] != 2 {
                    failed.push(format!("{update}: not in WAL mode"));
                }
                let text = format!(
                    "{}\n\ndef added_{update}():\n    return 1\n",
                    service("shop", "till")
                );
                fs::write(shop.join("app.py"), text).unwrap();
                match run(json!({"repo_path":shop})) {
                    Ok(status) if status == "indexed" => {}
                    other => failed.push(format!("{update}: {other:?}")),
                }
            }
            stop.store(true, Ordering::Relaxed);
            failed
        });
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    });
}
