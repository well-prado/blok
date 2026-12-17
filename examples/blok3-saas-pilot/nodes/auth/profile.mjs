// Starter handler for @blok/auth profile (adapter: sql). Customize freely!
export default async function execute(input) {
  return { subject: input.subject, adapter: "sql" };
}
