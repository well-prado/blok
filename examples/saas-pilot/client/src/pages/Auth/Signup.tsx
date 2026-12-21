import { Form, Link } from "@inertiajs/react";

// Made by the blueprint: posts to /signup (workflows/v1/auth/page-signup-post), which sets the
// blok_session cookie and goes on; a failed form comes back with `errors.<field>`. A user with
// two-factor sign-in on (@blok/auth POST /auth/totp/enroll, then /auth/totp/confirm) comes back
// with `errors.totpCode`, and the form then asks for the authenticator code too.
export default function Signup({ title, errors }: BlokPages["Auth/Signup"]) {
  return (
    <main>
      <h1>{title}</h1>
      <Form action="/signup" method="post">
        {({ processing }) => (
          <>
            <label>
              Email
              <input id="email" name="email" type="email" autoComplete="email" required />
            </label>
            {errors.email && <p className="error">{errors.email}</p>}
            <label>
              Password
              <input id="password" name="password" type="password" autoComplete="new-password" required />
            </label>
            {errors.password && <p className="error">{errors.password}</p>}
            {errors.totpCode && (
              <>
                <label>
                  Authenticator code
                  <input id="totpCode" name="totpCode" inputMode="numeric" autoComplete="one-time-code" pattern="[0-9]{6}" maxLength={6} autoFocus required />
                </label>
                <p className="error">{errors.totpCode}</p>
              </>
            )}
            <button type="submit" disabled={processing}>Sign up</button>
          </>
        )}
      </Form>
      <Link href="/login">I have an account</Link>
    </main>
  );
}
