# Teams and roles (multi-tenant apps)

Most business apps sell to organizations, not people: a user belongs to one or
more teams (workspaces, companies), and what they may do depends on their role
in that team. `@blok/teams` gives you the tables and the node that creates a
team with its owner; the rest (listing a user's teams, inviting members,
checking a role) is plain SQL through the built-in `db/query@1` and `db/write@1`.

## Commands and files

```bash
blokctl add block @blok/auth --db sql     # users and tokens (see the auth guide)
blokctl add block @blok/teams --db sql
```

| Path | What it is |
|---|---|
| `nodes/v1/teams/create/` | `teams/create@1`: `{ ownerId, name }` in, `{ teamId, name }` out; writes the team and its owner in one transaction. |
| `workflows/v1/teams/create/create.json` | `POST /teams` for a signed-in user, who becomes the owner. |
| `migrations/NNNN_blok_teams.sql` | `blok_teams (id, slug, name, owner_id, created_at)` and `blok_team_members (team_id, user_id, role, created_at)`. |

## Example: teams, members and an owner-only action

```bash guide-test
blokctl init workspace --runtimes runtime.nodejs
cd workspace
blokctl add block @blok/teams --db sql
```

List the caller's teams. `${auth.subject}` is the signed-in user, so the route
must require auth:

```sql file=queries/teams/mine.sql
SELECT t.id, t.name, m.role
FROM blok_team_members m JOIN blok_teams t ON t.id = m.team_id
WHERE m.user_id = :user
ORDER BY t.created_at, t.id
```

```json file=workflows/v1/my-teams/my-teams.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "my-teams",
  "description": "Lists the teams the caller belongs to, with their role.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/me/teams", "auth": { "mode": "required" } } },
  "steps": [
    { "name": "teams", "node": "db/query@1", "inputs": { "query": "teams/mine", "params": { "user": "${auth.subject}" } } }
  ],
  "result": { "teams": "${teams.rows}" }
}
```

Add a member, but only when the caller owns the team. The check lives in the
same statement as the write: the `INSERT ... SELECT` adds a row only if the
caller is an owner, and `"expect": 1` turns "no row added" into
`sql_expect_failed`, which the route answers as 403.

```sql file=queries/teams/add-member.sql
INSERT INTO blok_team_members (team_id, user_id, role, created_at)
SELECT :team, :user, :role, CAST(CURRENT_TIMESTAMP AS TEXT)
WHERE EXISTS (
  SELECT 1 FROM blok_team_members
  WHERE team_id = :team AND user_id = :caller AND role = 'owner'
)
ON CONFLICT (team_id, user_id) DO NOTHING
```

```json file=workflows/v1/add-member/add-member.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "add-member",
  "description": "Adds a user to a team the caller owns.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/teams/:team/members",
      "status": 201,
      "auth": { "mode": "required" },
      "body": {
        "type": "object",
        "properties": {
          "user": { "type": "string", "minLength": 1 },
          "role": { "type": "string", "enum": ["member", "admin"] }
        },
        "required": ["user", "role"],
        "additionalProperties": false
      },
      "errors": { "sql_expect_failed": 403, "sql_constraint_failed": 409 }
    }
  },
  "steps": [
    {
      "name": "added",
      "node": "db/write@1",
      "inputs": {
        "query": "teams/add-member",
        "params": {
          "team": "${request.params.team}",
          "user": "${request.body.user}",
          "role": "${request.body.role}",
          "caller": "${auth.subject}"
        },
        "expect": 1
      }
    }
  ],
  "result": { "added": true }
}
```

Run it. Under `blokctl dev`, `Bearer dev:<user>` signs in as any user, so two
users are easy to play:

```bash guide-test
blokctl check
blokctl test teams/create@1

blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
ANA='authorization: Bearer dev:ana'
BOB='authorization: Bearer dev:bob'
JSON='content-type: application/json'

TEAM=$(curl -s -X POST http://127.0.0.1:3000/teams -H "$ANA" -H "$JSON" \
  -d '{"name": "Acme"}' | jq -r .teamId)

# Ana owns the team, so she can add Bob; Bob is only a member, so he cannot add anyone.
curl -s -X POST "http://127.0.0.1:3000/teams/$TEAM/members" -H "$ANA" -H "$JSON" \
  -d '{"user": "bob", "role": "member"}' | grep '"added":true'
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:3000/teams/$TEAM/members" \
  -H "$BOB" -H "$JSON" -d '{"user": "eve", "role": "member"}')" = 403

curl -s http://127.0.0.1:3000/me/teams -H "$BOB" | grep '"role":"member"'
kill %1
```

## Team roles and token roles

There are two kinds of role, and they do different jobs:

- **Token roles** (`${auth.roles}`, checked by a trigger's `"roles": ["admin"]`)
  are global: who runs the system (operators, support). They come from the JWT.
- **Team roles** (`blok_team_members.role`) are per team: what a user may do in
  *this* customer's data. Check them in SQL, against the team the request names,
  as `add-member.sql` does.

Every query that reads team data should filter by a team the caller belongs to
(join `blok_team_members` on `:user`). That one habit is what keeps one
customer from reading another's rows.

## Pitfalls

- **Never trust a team id from the request alone.** Always join it with the
  caller's membership.
- **Do not put the team in the token** unless tokens are reissued when
  membership changes; reading membership per request is simpler and always current.
- **`ON CONFLICT ... DO NOTHING` plus `expect: 1`** also answers 403 for a member
  who is already there; split the cases if your UI needs to tell them apart.
- Add your own columns (invites, plans) in **a new migration of your own**, never
  by editing the block's.

## Reference

- [ADR 0044: blocks v2](../architecture/adr-0044-blocks-v2.md),
  [ADR 0020: SQL on the host database](../architecture/adr-0020-block-sql-on-host-database.md),
  [security model](../history/architecture/security-model.md)
- [auth guide](auth.md), [database guide](database.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [versioning](../releases/versioning.md)
