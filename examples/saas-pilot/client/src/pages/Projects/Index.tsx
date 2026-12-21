import { Link, usePage } from "@inertiajs/react";

// Made by the blueprint: the props are what workflows/v1/projects/page-list returns
// (`BlokPages["Projects/Index"]`, .blok/pages.d.ts).
export default function Index({ projects, nextCursor }: BlokPages["Projects/Index"]) {
  const { flash } = usePage() as unknown as { flash?: { success?: string } };
  return (
    <main>
      <header>
        <h1>Projects</h1>
        <Link href="/app/projects/new">New</Link>
        <Link href="/logout" method="post" as="button">Sign out</Link>
      </header>
      {flash?.success && <p className="flash">{flash.success}</p>}
      <table>
        <thead>
          <tr>
            <th>Name</th>
            <th>Description</th>
            <th>Archived</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {projects.map((row) => (
            <tr key={row.id}>
              <td>{String(row.name ?? "")}</td>
              <td>{String(row.description ?? "")}</td>
              <td>{row.archived == null ? "" : row.archived ? "Yes" : "No"}</td>
              <td>
                <Link href={`/app/projects/${row.id}/edit`}>Edit</Link>
                <Link href={`/app/projects/${row.id}`} method="delete" as="button">Delete</Link>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {nextCursor && <Link href={`/app/projects?cursor=${encodeURIComponent(nextCursor)}`}>Next page</Link>}
    </main>
  );
}
