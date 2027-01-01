# Sign in with Google, GitHub and Apple

People open your app and press **Continue with Google**, **GitHub** or **Apple**. `@blok/auth --with social` brings the buttons,
the way to each provider and back, and the session. The users live in your app's own database: no other service holds them.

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
| `GET /auth/social/google/start?returnTo=/app` | Sends the browser to Google. The same with `github` and `apple`. |
| `GET /auth/social/google/callback` | The way back: opens the session (cookie `blok_session`) and goes to `returnTo`. |
| `POST /auth/social/apple/callback` | Apple answers with a form its page posts. This sends the browser on to the `GET` above, and opens nothing by itself. |
| `/auth/social/confirm`, `/auth/social/email`, `/auth/social/totp` | Small pages: the code sent by e-mail, an address when the account shares none, the second factor. |

## Give it the clients

Each provider asks where to send people back. It is always your app's address and this path:

```text
https://your-app.example/auth/social/google/callback
https://your-app.example/auth/social/github/callback
https://your-app.example/auth/social/apple/callback
```

- **On BLOK Cloud**, the project's **Integrations > Social sign-in** shows these addresses ready to copy, makes the GitHub client for
  you, and reads the files Google and Apple give.
- **Anywhere else**, make an OAuth client of type "Web application" in the
  [Google console](https://console.cloud.google.com/auth/clients), and a [GitHub App](https://github.com/settings/apps/new) with the
  account permission "Email addresses: read-only" and "Any account" (an OAuth App works too). Then:

```bash guide-test
blokctl connection add social --name social \
  --field google.clientId=1234.apps.googleusercontent.com --field google.clientSecret=GOCSPX-example \
  --field github.clientId=Iv23example --field github.clientSecret=example
```

Leave out the providers you do not want. In production set `BLOK_PUBLIC_URL` to the address people open, with no slash at the end
(BLOK Cloud sets it). `blokctl dev` uses `http://localhost:3000` by itself: register that address too to try it on your computer.

```bash guide-test
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health
curl -s http://localhost:3000/auth/social | grep 'Continue with GitHub'
curl -si 'http://localhost:3000/auth/social/google/start?returnTo=/app' | grep -i '^location: https://accounts.google.com/'
kill %1
```

### Apple

Apple needs a paid Apple Developer account, and an app on `https`: it signs nobody in on `localhost`, where the button is not shown. In
[Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/identifiers/list):

1. **An App ID** (Identifiers, +, App IDs), with *Sign in with Apple* ticked. Use the one of your iPhone app if you have one: a person is then the
   same in both.
2. **A Services ID** (Identifiers, +, Services IDs), such as `com.example.shop.web`: this is the client ID. Open it, tick *Sign in with Apple*, and in
   *Configure* choose the App ID, your domain (`your-app.example`) and the return URL above.
3. **A key** (Keys, +) with *Sign in with Apple*, for that App ID. Apple lets you download its `.p8` file once.

```bash guide-test
blokctl connection add social --name social \
  --field apple.clientId=com.example.shop.web --field apple.teamId=ABCDE12345 --field apple.keyId=ABC1234567 \
  --field apple.privateKey="$(cat AuthKey_ABC1234567.p8 2>/dev/null || echo the-text-of-the-file)"
```

The Team ID is at the top right of Apple's page, and the Key ID is in the name of the file. The app signs Apple's client secret with the key at each
sign-in: nothing has to be renewed every six months. `connection add` writes the whole connection, so give the fields of every provider in one command.

People may **hide their e-mail**: Apple then gives your app an address of its own (`..@privaterelay.appleid.com`) that reaches them. It only takes mail from
senders you registered: in Apple's *Services > Sign in with Apple for Email Communication*, add the domain your app sends from. Apple sends the e-mail the first
time a person comes; your app keeps it. For a button on a page of your own, follow
[Apple's rules for its look](https://developer.apple.com/design/human-interface-guidelines/sign-in-with-apple).

## The buttons on your own page

A link is all a button is:

```html
<a href="/auth/social/google/start?returnTo=/app">Continue with Google</a>
```

To show only the providers that are on, give your page `auth/social-providers@1`, bound to the connection:

```json
{ "name": "social", "node": "auth/social-providers@1", "inputs": { "returnTo": "/app", "publicUrl": "${env.BLOK_PUBLIC_URL}" }, "connect": { "social": "social" } }
```

It answers `providers` (`name`, `label`, `href`, `mode`), and `test`, true while a provider runs on BLOK Cloud's test sign-in. After an
error people come back to `/auth/social?error=<code>`. To send them to your page instead, change the `errorBody` of
`workflows/v1/auth/social-start` and `social-callback`, and pass the page's `error` to the node: `message` says it in words.

## One person, two providers

A person is the number the provider gives them, never their e-mail. The first time an account comes:

| The account | What happens |
|---|---|
| Google, `@gmail.com` or a company on Google Workspace | It joins the person who has that e-mail in your app, or makes a new one, at once: Google answers for the mailbox. |
| Apple, `@icloud.com`, `@me.com`, `@mac.com` or an address that hides the person's | The same: the mailbox is Apple's. |
| Google or Apple with any other e-mail, and GitHub | A code goes to that e-mail, and the account joins or is made only when it is typed. The provider checked the address once, and it may have changed hands since. |
| No confirmed e-mail (GitHub may share none) | The person types an address and proves it with a code. |

The next times the button is enough. The page of the code says which account, at which provider, is about to be connected to which e-mail
(change it in `templates/auth/social-code.html`), and the code works only for that sign-in, in that browser.

**So the app has to send the code**, or nobody new gets in with GitHub, or with an e-mail the provider does not answer for:
`workflows/v1/auth/deliver-code` only writes the message until you add the step that mails it. Until then such a sign-in ends with "this app cannot send e-mail yet" instead of asking for a code, and
`blokctl check` warns you (`Sign-in messages:`). With [`@blok/mail`](mail.md), that is this step after `message`:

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
- **Apple's way back is a form**, so a proxy or a firewall in front of the app must let `POST /auth/social/apple/callback` through.
- **Apps for phones** (Apple's own sign-in window in an iPhone app) are not part of it yet.
- `--with oidc` stays for any other OpenID Connect provider (Microsoft, Auth0, your company's).
