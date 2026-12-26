use std::sync::Mutex;

use blok_domain::JsonSchema;
use blok_engine::{Logger, Measure, NodeLine, SpanSink};
use serde_json::json;

use super::*;

/// Keeps each line as (run, message, printed), and refuses every metric.
#[derive(Default)]
struct Heard(Mutex<Vec<(String, String, bool)>>);

impl Heard {
    fn take(&self) -> Vec<(String, String, bool)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl Logger for Heard {
    fn info(&self, _message: &str) {}
    fn error(&self, _message: &str) {}
    fn line(&self, line: NodeLine) -> Option<NodeLine> {
        let run = line.origin.run_id.unwrap_or_default();
        let said = (run, line.message, line.printed);
        self.0.lock().unwrap().push(said);
        None
    }
}

impl SpanSink for Heard {
    fn record(&self, _span: blok_domain::Span) {}
    fn measure(&self, measure: Measure) -> Option<String> {
        Some(format!("{:?} is refused", measure.name))
    }
}

/// Runs `body` as a handler of `kind`, once per run id, on one worker, and gives every line.
async fn lines_of(
    kind: LocalWorkerKind,
    file: &str,
    body: &str,
    runs: &[&str],
) -> Vec<(String, String, bool)> {
    let dir = std::env::temp_dir().join(format!("blok-telling-{file}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(file);
    std::fs::write(&path, body).unwrap();
    let worker = PersistentLocalWorker::with_pool_size(Arc::new(kind.launch()), 1);
    let heard = Arc::new(Heard::default());
    let any = || JsonSchema::object(BTreeMap::new(), vec![]);
    for run in runs {
        let contract = NodeContract::new("test/says@1", any(), any());
        let mut ctx = NodeContext::new(contract, Arc::clone(&heard) as Arc<dyn Logger>);
        ctx.metrics = Arc::clone(&heard) as Arc<dyn SpanSink>;
        ctx.run_id = Some((*run).to_owned());
        let _ = worker.execute("test/says@1", &path, &json!({}), &ctx).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
    heard.take()
}

fn said(run: &str, message: &str, printed: bool) -> (String, String, bool) {
    (run.to_owned(), message.to_owned(), printed)
}

#[tokio::test]
async fn a_line_said_after_the_answer_never_takes_the_run_of_the_next_request() {
    let js = "export default async function (_, ctx) {
  if (ctx.runId === 'a') setTimeout(() => { ctx.log.info('late'); console.log('late print'); }, 20);
  else await new Promise((resolve) => setTimeout(resolve, 80));
  ctx.log.info('mine');
  return {};
}";
    let lines = lines_of(LocalWorkerKind::NodeJs, "late.mjs", js, &["a", "b"]).await;
    assert_eq!(lines, [said("a", "mine", false), said("b", "mine", false)]);
}

#[tokio::test]
async fn prints_become_whole_lines_and_none_is_lost_when_the_worker_dies() {
    let js = "export default async function () {
  process.stdout.write('one ');
  process.stdout.write('line\\n');
  console.error('two', { a: 1 });
  process.stderr.write('no end');
  if (globalThis.again) { console.log('dying'); setTimeout(() => { throw new Error('gone'); }); await new Promise(() => {}); }
  globalThis.again = true;
  return {};
}";
    for (kind, file) in [
        (LocalWorkerKind::NodeJs, "p.mjs"),
        (LocalWorkerKind::Bun, "b.mjs"),
    ] {
        let lines = lines_of(kind, file, js, &["a", "b"]).await;
        let mut expected = Vec::new();
        for run in ["a", "b"] {
            expected.extend([said(run, "one line", true), said(run, "two { a: 1 }", true)]);
            let last = if run == "a" { "no end" } else { "dying" };
            expected.push(said(run, last, true));
        }
        let plain = |line: &(String, String, bool)| {
            let message = line.1.split_whitespace().collect::<Vec<_>>().join(" ");
            (line.0.clone(), message.replace("a: 1,", "a: 1"), line.2)
        };
        assert_eq!(
            lines.iter().map(plain).collect::<Vec<_>>(),
            expected,
            "{file}"
        );
    }
}

#[tokio::test]
async fn python_prints_and_the_logging_module_are_lines_of_their_run() {
    let py = "import logging, sys, threading
def execute(input, ctx):
    print('a', end=' ')
    print('b')
    logging.getLogger('app').warning('from logging')
    thread = threading.Thread(target=lambda: ctx['log'].info('from a thread'))
    thread.start(); thread.join()
    sys.stdout.write('no end')
    raise RuntimeError('boom')
";
    let lines = lines_of(LocalWorkerKind::Python3, "p.py", py, &["a"]).await;
    let expected = [
        said("a", "a b", true),
        said("a", "from logging", true),
        said("a", "from a thread", false),
        said("a", "no end", true),
    ];
    assert_eq!(lines, expected);
}

#[tokio::test]
async fn a_refused_metric_and_a_huge_line_never_fail_the_handler() {
    let js = "export default async function (_, ctx) {
  ctx.metrics.count('Bad Name');
  ctx.metrics.gauge('nothing');
  ctx.metrics.time();
  ctx.log.info('x'.repeat(100000), { big: 'y'.repeat(100000) });
  ctx.log.info('\\u{1f600}'.slice(0, 1));
  ctx.log.info(undefined);
  ctx.log.info({ a: 1 });
  return {};
}";
    let lines = lines_of(LocalWorkerKind::NodeJs, "m.mjs", js, &["a"]).await;
    let messages: Vec<&str> = lines.iter().map(|line| line.1.as_str()).collect();
    assert_eq!(messages[0], "ctx.metrics: \"Bad Name\" is refused");
    assert_eq!(
        messages[1],
        "ctx.metrics: nothing was given a value that is not a number"
    );
    assert!(messages[2].starts_with("ctx.metrics: "), "{}", messages[2]);
    assert_eq!(messages[3].len(), 65_536);
    assert_eq!(messages[4..], ["\u{fffd}", "undefined", "{ a: 1 }"]);
}
