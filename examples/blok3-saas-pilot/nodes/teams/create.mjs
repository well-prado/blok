// Starter handler for @blok/teams (adapter: sql). Customize freely!
export default async function execute(input) {
  const slug = input.name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
  return { teamId: `team_${slug || "org"}_${Date.now()}`, name: input.name };
}
