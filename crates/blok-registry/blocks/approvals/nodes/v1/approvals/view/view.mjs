// Official @blok/approvals, the page's data (adapter: {{ADAPTER}}). Reads only.
import { approval, sha256 } from "../lib/lib.mjs";

const INPUT = { email: "email", number: "number", date: "date" };

const nothing = (id) => ({
  status: 404, id, token: "", title: "", details: "", person: "", requestedBy: "", until: "", open: false, decision: false,
  text: false, form: false, refusing: false, fields: [], problem: "", ended: "This link is not valid.", comment: "",
});

function ended(row, person, now) {
  const name = row.decided_name ?? row.decided_by;
  if (row.status === "withdrawn") return "This is no longer needed.";
  if (row.decided_by === null && row.status !== "open") return "The time to answer is over.";
  if (row.status !== "open") return `${{ approved: "Approved", refused: "Refused", answered: "Answered" }[row.status]} by ${name}.`;
  if (Number(person.round) !== Number(row.round)) return "This was handed to other people.";
  return now >= Number(row.expires_at_ms) ? "The time to answer is over." : "";
}

export default async function execute(input, ctx) {
  const row = input.token ? await approval(ctx, input.id) : null;
  if (!row) return nothing(input.id);
  const { rows: [person] } = await ctx.sql(
    "SELECT * FROM blok_approval_approvers WHERE approval_id = $1 AND token_hash = $2", [row.id, sha256(input.token)]);
  if (!person) return nothing(input.id);
  const over = ended(row, person, ctx.now);
  const open = over === "";
  const fields = JSON.parse(row.form_json).map((f) => ({
    name: f.name, label: f.label, required: f.required, options: f.options,
    text: !["textarea", "select", "checkbox"].includes(f.type), area: f.type === "textarea",
    select: f.type === "select", checkbox: f.type === "checkbox", input: INPUT[f.type] ?? "text",
  }));
  return {
    status: 200, id: row.id, token: open ? input.token : "", title: row.title, details: row.details,
    person: person.name ?? person.approver_id, requestedBy: row.requested_by ?? "",
    until: new Date(Number(row.expires_at_ms)).toISOString().slice(0, 16).replace("T", " "),
    open, decision: row.kind === "decision", text: row.kind === "text", form: row.kind === "form",
    refusing: input.choice === "refuse", fields, problem: open ? (input.problem ?? "") : "", ended: over,
    comment: open ? "" : (row.comment ?? ""),
  };
}
