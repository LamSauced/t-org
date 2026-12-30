# Email

The assistant can send email from your own mailbox, one message or a batch,
always after you've seen exactly what goes out.

## Set up (Settings → Email)

Enter your address, the name recipients see, and your provider's SMTP server.
The Gmail, Fastmail, iCloud and Yahoo buttons fill in server, port and security.
These providers need an **app password**, made in your account's security
settings, not your normal password. t-org signs in once to check the settings
before saving; the password is stored encrypted. *Send me a test email* sends one
to yourself.

Security: TLS (port 465) or STARTTLS (587). "None" sends the password
unencrypted; only use it for a mail server on your own network. Like other
addresses users enter, SMTP servers on the server's local network are refused
for regular users unless an admin allows that (Admin → Server).

## How sending works

1. Ask in chat, e.g. "Email Ana, Ben and Cy about Saturday's shift, greet each by name".
2. The assistant calls **email_draft_batch**: the whole batch (up to 50 messages,
   up to 20 recipients each) is checked and saved as a draft. Nothing is sent.
   It shows you the preview.
3. When you want it sent, it calls **email_send_batch** with the draft's id. The
   chat pauses with one approval card listing every message (recipients, subject,
   first line). **Allow** sends them; **Deny** doesn't.

Guarantees:
- What you approve is what is sent: the send step only takes a draft id, so the
  model can't change the content after you've seen it.
- Each draft is sent at most once; drafts older than a day can't be sent (ask
  for a new one).
- Messages go out one by one; each gets its own result. A failure (e.g. a
  rejected address) doesn't stop the rest and is reported back to the assistant
  and shown under Settings → Email → Recent batches, where drafts can also be discarded.
- Sending asks first by default (Settings → Tools → *Email send batch*). You can
  turn that off, but then the assistant sends without showing you first.

The email tools only exist for users who have set up an account.

## Formatting

The assistant writes the body in Markdown (bold, lists, links, tables). Each
email goes out with both a formatted HTML part and the plain text, so it reads
well everywhere. For safety, raw HTML from the model is shown as text (no hidden
markup or tracking pixels), images are left out, and only http(s)/mailto links
are kept. Asking for a "plain text email" sends text only.

## Attachments

- **Files you upload**: the paperclip in the chat composer. The files are kept per
  user (Settings → Files; up to 15 MB each, 250 MB in total), so you
  can also say "attach the report I uploaded yesterday" later (`file_list`).
- **Your notes** (sent as `.md`) and **calendar events** (as `.ics`, which
  recipients can add to their calendar).
- **Text files the assistant writes** (CSV, TXT, JSON, ICS…), up to 1 MB each.
- **Files in your working folder** (see docs/files.md).

Up to 10 attachments and 15 MB per email. Attachments are copied into the draft
when it's made, so what you approve is what's sent, even if a note changes
afterwards. The approval card lists them. Binary files are sent base64-encoded.

## Limits

Sent through your SMTP server, so your provider's sending and size limits apply
(Gmail: a few hundred messages per day for personal accounts, 25 MB per message).
No inline images yet, and no reading of your inbox.
