import { Form, Link } from "@inertiajs/react";

// Made by the blueprint: workflows/v1/projects/page-edit, and the form goes to page-update; a field the server
// refuses comes back in `errors.<field>`.
export default function Edit({ row, errors }: BlokPages["Projects/Edit"]) {
  return (
    <main>
      <h1>Edit</h1>
      <Form action={`/app/projects/${row.id}`} method="put">
        {({ processing }) => (
          <>
            <label>
              Name
              <input id="name" name="name" defaultValue={row.name ?? ""} required />
            </label>
            {errors.name && <p className="error">{errors.name}</p>}
            <label>
              Description
              <input id="description" name="description" defaultValue={row.description ?? ""} />
            </label>
            {errors.description && <p className="error">{errors.description}</p>}
            <label>
              Archived
              <select id="archived" name="archived" defaultValue={row.archived == null ? "" : row.archived ? "true" : "false"}>
                <option value="">-</option>
                <option value="true">Yes</option>
                <option value="false">No</option>
              </select>
            </label>
            {errors.archived && <p className="error">{errors.archived}</p>}
            <button type="submit" disabled={processing}>Save</button>
          </>
        )}
      </Form>
      <Link href="/app/projects">Back</Link>
    </main>
  );
}
