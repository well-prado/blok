# Sign in with Google and GitHub

People open your app and press **Continue with Google** or **Continue with GitHub**. `@blok/auth --with social` brings the
buttons, the way to each provider and back, and the session. The users live in your app's own database: no other service
holds them.

## Add it

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl add block @blok/auth --db sql --with social
blokctl check
blokctl test
```

An app that has the block already runs the same `add block` line with the parts it has and `social`.

| Route | What it does |
|---|---|
| `GET /auth/social` | A page with one button per provider. Change `templates/auth/social.html`, or make a page of your own. |
| `GET /auth/social/google/start?returnTo=/app` | Sends the browser to Google. The same with `github`. |
| `GET /auth/social/google/callback` | The way back: opens the session (cookie `blok_session`) and goes to `returnTo`. |
| `/auth/social/confirm`, `/auth/social/email`, `/auth/social/totp` | Small pages: the code sent by e-mail, an address when the account shares none, the second factor. |

## Give it the two clients

Each provider asks where to send people back. It is always your app's address and this path:

```text
https://your-app.example/auth/social/google/callback
https://your-app.example/auth/social/github/callback
```

- **On BLOK Cloud**, the project's **Integrations > Social sign-in** shows these addresses ready to copy, makes the GitHub client for
  you and reads the file Google gives.
- **Anywhere else**, make an OAuth client of type "Web application" in the
  [Google console](https://console.cloud.google.com/auth/clients), and a [GitHub App](https://github.com/settings/apps/new) with the
  account permission "Email addresses: read-only" and "Any account" (an OAuth App works too). Then:

```bash guide-test
blokctl connection add social --name social \
  --field google.clientId=1234.apps.googleusercontent.com --field google.clientSecret=GOCSPX-example \
  --field github.clientId=Iv23example --field github.clientSecret=example
```

Leave out the provider you do not want. In production set `BLOK_PUBLIC_URL` to the address people open, with no slash at the end
(BLOK Cloud sets it). `blokctl dev` uses `http://localhost:3000` by itself: register that address too to try it on your computer.

```bash guide-test
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
curl -s http://localhost:3000/auth/social | grep 'Continue with GitHub'
curl -si 'http://localhost:3000/auth/social/google/start?returnTo=/app' | grep -i '^location: https://accounts.google.com/'
kill %1
```

## The buttons on your own page

A link is all a button is:

```html
<a href="/auth/social/google/start?returnTo=/app">Continue with Google</a>
```

To show only the providers that are on, give your page `auth/social-providers@1`, bound to the connection:

```json
{ "name": "social", "node": "auth/social-providers@1", "inputs": { "returnTo": "/app" }, "connect": { "social": "social" } }
```

It answers `providers` (`name`, `label`, `href`, `mode`), and `test`, true while a provider runs on BLOK Cloud's test sign-in. After an
error people come back to `/auth/social?error=<code>`. To send them to your page instead, change the `errorBody` of
`workflows/v1/auth/social-start` and `social-callback`, and pass the page's `error` to the node: `message` says it in words.

## One person, two providers

A person is the number the provider gives them, never their e-mail. The first time a Google or GitHub account comes:

| The account | What happens |
|---|---|
| Google, `@gmail.com` or a company on Google Workspace | It joins the person who has that e-mail in your app, or makes a new one, at once: Google answers for the mailbox. |
| Google with any other e-mail, and GitHub | A code goes to that e-mail, and the account joins or is made only when it is typed. The provider checked the address once, and it may have changed hands since. |
| No confirmed e-mail (GitHub may share none) | The person types an address and proves it with a code. |

The next times the button is enough. The page of the code says which account, at which provider, is about to be connected to which e-mail
(change it in `templates/auth/social-code.html`), and the code works only for that sign-in, in that browser.

**So the app has to send the code**, or nobody new gets in with GitHub: `workflows/v1/auth/deliver-code` only writes the message until you add the step
that mails it. With [`@blok/mail`](mail.md), that is this step after `message`:

```json
{
  "name": "send",
  "node": "mail/send-template@2",
  "inputs": { "to": "${request.body.email}", "subject": "Your sign-in code", "template": "login-code", "text": "${message.text}" },
  "connect": { "mail": "mail" },
  "onError": [{ "fail": "code_not_sent", "message": "The code could not be sent." }]
}
```

`code_not_sent` is an error these routes know how to say. An app that has `--with code` too gives it a status in `code-request`: `"code_not_sent": 502`.

Without an API key, `blokctl dev` writes each mail to `.blok/mail-outbox/`: read the code there. The Studio does not show it.

## Two-factor

A person who turned two-factor on (`--with totp`) gives the authenticator or a recovery code at `/auth/social/totp` before the session opens, and before
a new account is connected to theirs.

## What is kept

- **The runs of these routes store no value** ([`neverStore`](storing-nothing.md)): the Studio shows that they ran, how long they took and the code of an
  error. A sign-in that a crash cuts short is not taken up again: the person presses the button once more. `add block` accepts what `blokctl check` says
  of that (`not-resumed`) in blok.json `verifyAllow`. The workflows you call from them, `deliver-code` too, store nothing either, so they cannot `wait` or `undo`.
- **The cookies of a sign-in under way** (`state`, `pending`, `mfa`) have the `__Host-` prefix when `BLOK_PUBLIC_URL` is https: only this very host can set
  them. On `http://localhost` they have plain names. A route of your own reads them with `auth/social-cookie@1`, not with `${request.cookies..}`.

## Only people you know

New people get an account. To let in only those who have one, add `"allowSignup": false` to the inputs of `auth/social-link@1` (twice, in
`social-callback`) and of `auth/social-confirm@1` (in `social-confirm`). The others read "There is no account with this e-mail here."

## Pitfalls

- **The address back must match letter by letter** at the provider: `https`, the host, the path. After a new domain, register its address
  too, or the provider refuses.
- **The session lasts 15 minutes**, as with the password form ([auth](auth.md)). People press the button again, with nothing to type.
- **Not with `--with tenants` yet**: use `--with oidc` there.
- **Sign in with Apple** and apps for phones are not part of it yet.
- `--with oidc` stays for any other OpenID Connect provider (Microsoft, Auth0, your company's).
