// Official @blok/teams multi-tenant workspace & RBAC creator (adapter: {{ADAPTER}}).
// Persists the team and binds `ownerId` with the `owner` role in one transaction of the project
// database (`ctx.sql`), shared by every replica of the server.
// Its tables come from the block's migration (migrations/NNNN_blok_teams.sql); it runs no DDL.
import { randomUUID } from "node:crypto";

export default async function execute(input, ctx) {
  const name = String(input.name || "").trim();
  if (!name) {
    const err = new Error("Team name is required.");
    err.code = "invalid_input";
    throw err;
  }
  const baseSlug = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "team";
  const teamId = `team_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const slug = `${baseSlug}-${teamId.slice(-6)}`;
  const now = new Date(ctx.now ?? Date.now()).toISOString();
  await ctx.sql([
    {
      sql: "INSERT INTO blok_teams (id, slug, name, owner_id, created_at) VALUES ($1, $2, $3, $4, $5)",
      params: [teamId, slug, name, input.ownerId, now],
    },
    {
      sql: "INSERT INTO blok_team_members (team_id, user_id, role, created_at) VALUES ($1, $2, 'owner', $3)",
      params: [teamId, input.ownerId, now],
    },
  ]);
  return { teamId, name };
}
