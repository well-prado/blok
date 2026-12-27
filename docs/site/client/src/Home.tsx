// The first page: what BLOK is, how to install it, and every page of the menu.
import { Link } from "@inertiajs/react";
import { useState } from "react";
import type { NavSection } from "./Menu";

const INSTALL = "curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh";

const NODES = [
  { id: "orders/create@1", effect: "db", ms: "4 ms", language: "TypeScript" },
  { id: "payments/charge@1", effect: "payment", ms: "212 ms", language: "Go" },
  { id: "queue/enqueue@1", effect: "db", ms: "2 ms", language: "built in" },
];

export function Home({ sections }: { sections: NavSection[] }) {
  return (
    <main id="content" className="home">
      <div className="opening">
        <div>
          <h1>Backends made of small, tested nodes</h1>
          <p className="lead">
            A node does one thing behind a closed contract, in any of 13 languages. A workflow, in JSON, says which run and in what
            order. BLOK checks them together before anything starts, and finishes a run after a crash.
          </p>
          <p className="actions">
            <Link href="/docs/getting-started" className="primary">Get started</Link>
            <Link href="/docs/concepts">Read the concepts</Link>
          </p>
          <Install />
        </div>
        <Run />
      </div>
      <div className="index">
        {sections.map((s) => (
          <section key={s.section}>
            <h2>{s.section}</h2>
            <ul>
              {s.pages.filter((p) => p.slug !== "index").map((p) => (
                <li key={p.slug}><Link href={p.href}>{p.title}</Link></li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    </main>
  );
}

function Install() {
  const [said, setSaid] = useState("Copy");
  const copy = () => {
    const say = (text: string) => {
      setSaid(text);
      setTimeout(() => setSaid("Copy"), 1600);
    };
    navigator.clipboard.writeText(INSTALL).then(() => say("Copied"), () => say("Not copied"));
  };
  return (
    <div className="install">
      <code>{INSTALL}</code>
      <button type="button" onClick={copy}>{said}</button>
    </div>
  );
}

/** One run, as Studio draws it: the blocks, and what each took. */
function Run() {
  return (
    <figure className="run" role="img" aria-label="A run of a workflow: POST /orders calls three nodes, one after the other.">
      <div className="run-trigger"><span>POST</span> /orders</div>
      {NODES.map((node) => (
        <div className="run-node" key={node.id}>
          <strong>{node.id}</strong>
          <span className="ms">{node.ms}</span>
          <small>{node.language}</small>
          <small className="effect">{node.effect}</small>
        </div>
      ))}
      <div className="run-end">201 <span>finished once, journaled</span></div>
    </figure>
  );
}
