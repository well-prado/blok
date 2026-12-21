import { Form, Link } from "@inertiajs/react";

// Made by the blueprint: workflows/v1/projects/page-new, and the form goes to page-create; a field the server
// refuses comes back in `errors.<field>`.
export default function Create({ title, errors }: BlokPages["Projects/Create"]) {
  return (
    <main>
      <h1>{title}</h1>
      <Form action="/app/projects" method="post">
        {({ processing }) => (
          <>
            <label>
              Name
              <input id="name" name="name" required />
            </label>
            {errors.name && <p className="error">{errors.name}</p>}
            <label>
              Description
              <input id="description" name="description" />
            </label>
            {errors.description && <p className="error">{errors.description}</p>}
            <label>
              Archived
              <select id="archived" name="archived" defaultValue="">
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
