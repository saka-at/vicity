# ViCity report relay

A Cloudflare Worker between the launcher and a Fluxer channel. The launcher (open source, so it can keep no secret)
posts crash reports and feedback to this Worker; only the Worker knows the channel's webhook URL.

It runs on Cloudflare's free plan: Workers (100,000 requests a day) and one SQLite-backed Durable Object for the
counters. No KV, R2 or paid feature is used.

## What it does with a report

- Takes only `POST /v1/report` from a `vicity-launcher/<version>` client, or `jaxe-launcher/<version>` (the
  launcher's name before the rename to ViCity); requests made by a web page are refused. The tester key comes in
  `X-ViCity-Tester`, or `X-Jaxe-Tester` (its old name); the new one counts when both are sent.
  Launchers send the new names (`RELAY_CLIENT` and `RELAY_TESTER_HEADER` in `launcher/src-tauri/src/reports.rs`,
  `$RelayClient` / `$RelayTesterHeader` in `release/vicity.ps1`); launchers from before the rename send the old
  ones. The relay's address (`*.jaxe-reports.workers.dev`) is the Cloudflare account's subdomain and stays.
- Rate limits per address (3 an hour, 8 a day) and caps the channel at 300 messages a day. Addresses are kept only
  as a salted hash, for a day.
- Checks the fields against a fixed schema, cuts each to size and shows them inside code blocks, with mentions
  disarmed.
- Takes a logs zip only when it is under 2 MB and holds nothing but flat `.log`, `.err`, `.txt` and `.ini` files.
  The zip is not unpacked or stored: it is passed on to the channel as an attachment.
- Counts repeats of one crash (by the launcher's signature): the first 3 a day are posted in full, later ones only
  as a one-line count at 5, 10, 25, 50, 100, ...

The numbers are the `[vars]` of `wrangler.toml`.

## Report replies

`POST /v1/report` keeps the HTTP status and legacy fields. HTTP 200 has `ok: true`, `id` and `duplicate`.
Errors keep `ok: false` and `error`. Both include `outcome` and the existing eight-hex-digit report `id`
(`null` on errors before assignment). Only full report messages include the reference in the channel.

```json
{"ok":true,"id":"a1b2c3d4","duplicate":false,"outcome":{"version":1,"state":"posted-text","logs":"dropped"}}
```

In version 1, `posted-*` means the chat service returned HTTP 2xx directly for that request. This gives no evidence
that a maintainer received or read anything. Treat missing or unfamiliar outcomes and versions as unknown.

| `outcome.state` | Meaning |
| --- | --- |
| `posted-with-logs` | The service accepted the report request with the zip (`logs: "accepted"`). |
| `posted-text` | The service accepted the text. `logs: "omitted"` means no file reached the relay. `"dropped"` means a direct 4xx on the upload led to a successful text-only retry. A redirected upload leaves logs `"unknown"`. |
| `counted-only` | The relay counted a repeat and made no webhook request (`duplicateKind: "quiet"`). |
| `posted-milestone` | The service accepted only a one-line count (`duplicateKind: "milestone"`). |
| `rejected` | The relay declined the request or the last webhook attempt returned a direct 4xx. |
| `unknown` | The webhook result was inconclusive, including 5xx, a network error or a redirect. A redirect can change POST to GET, so even legacy success can have this outcome. |

Both successful repeat paths keep `duplicate: true`. A failed milestone still has `outcome.duplicateKind`.
Full report attempts include `outcome.logs` even on failure. A refused upload stays `"dropped"` if the retry
fails. An inconclusive upload is `"unknown"`. Only upload 4xx responses other than 429 trigger one text-only
retry. Webhook failures keep HTTP 502 and `error: "upstream"`. Relay limits keep HTTP 429.

If the webhook returns HTTP 429 directly on upload, the relay skips the retry and returns HTTP 502 with
`error: "upstream"`, `state: "rejected"` and `logs: "dropped"`. This rejection can be temporary.

`outcome.version` versions this reply independently. The owner decision on the incident-signature version
shared with both launchers is pending. Signature handling and repeat counting are unchanged.

## Deploy

Needs Node.js and a Cloudflare account (free).

1. In Fluxer: channel settings > Webhooks > create one, copy its URL. Use a channel only maintainers can read: the
   logs players send are redacted (user name, PC name, network addresses) but still theirs.
2. In this folder:

   ```
   npx wrangler login
   npx wrangler deploy
   npx wrangler secret put FLUXER_WEBHOOK_URL    (paste the webhook URL)
   npx wrangler secret put IP_SALT               (any long random text)
   npx wrangler secret put ADMIN_PASSWORD        (for the tester-key page, /admin)
   ```

   `deploy` prints the Worker's address, like `https://vicity-report-relay.<account>.workers.dev`.
3. Set that address, with `/v1/report` at its end, in both launchers: `REPORT_URL` in
   `launcher/src-tauri/src/reports.rs` and
   `$ReportUrl = 'https://vicity-report-relay.<account>.workers.dev/v1/report'` in `release/vicity.ps1`. While the latter is
   empty the launcher shows no report setting or button and sends nothing.

To try it before a release, start the launcher with the environment variable `VICITY_REPORT_URL` set to that address
and use Tools > Send Feedback.

## Tester keys

Testers, admins and moderators can get a personal key that lifts the per-address limits for their PC: 30 reports
an hour and 200 a day per key (`TESTER_PER_HOUR` / `TESTER_PER_DAY`), every report posted in full (also repeats of
a known crash), outside the channel's daily cap, and marked "from tester <name>" in the channel.

Keys are managed on the relay's admin page, `https://<the Worker's address>/admin`, from any browser (phone too).
It asks for the `ADMIN_PASSWORD` secret (10 characters or more; set it with `npx wrangler secret put
ADMIN_PASSWORD`; without it the page is off). There you can:

- add a tester (name, and their Fluxer user ID for your records): a key is made at once;
- copy a key, or a ready message for the tester with the key and where to enter it;
- rename someone, e.g. to their Fluxer tag (Karakus#3549): their key stays the same;
- make a new key for someone (the old one stops working at once) or remove them;
- export the list (name, Fluxer ID, key, date) as CSV or JSON.

The tester enters the key in the launcher under Tools > Tester Key. A key is per person, not per PC, so a tester can
use it on several PCs; a wrong key is refused, so a typo shows up at the first report.

The keys live in the Worker's Durable Object (Cloudflare stores it encrypted) and only the page shows them. The
page sends the password with each request (never a cookie), takes calls only from itself, and runs under a strict
Content-Security-Policy. Wrong passwords: after 10 in an hour from one address that address waits for the hour,
after 50 from everywhere every login does. To change the password, run `wrangler secret put ADMIN_PASSWORD` again.

## Cost

Everything here fits Cloudflare's free plan, and on the free plan going over a limit makes requests fail; nothing
is billed. Free limits per day: 100,000 Worker requests (10 ms CPU each), 100,000 Durable Object requests,
5 million rows read and 100,000 rows written. One report costs 1 Worker request, 2 Durable Object requests and
about 6 rows written, so the free plan holds over 15,000 reports a day; the relay caps the channel at 300.
Charges are only possible after upgrading to Workers Paid (5 USD a month) or adding a paid product, which needs a
payment method on the account.

`npm test` runs the Worker's tests (Node 20 or newer, no packages).

## If the webhook leaks or the channel is flooded

Delete the webhook in Fluxer, make a new one and run `npx wrangler secret put FLUXER_WEBHOOK_URL` again: no launcher
update is needed. Lower the `[vars]` limits and deploy again to throttle harder.

## What a client can still do

Anyone can read the launcher and send made-up reports that pass the schema. The limits keep that to a few messages
per address and 300 a day in total; treat what arrives as unverified, and do not run anything from an attached zip.
