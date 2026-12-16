# Security

## Reporting a vulnerability

Report it privately through GitHub's private vulnerability reporting on
[opencracken/highdive](https://github.com/opencracken/highdive): the
**Security** tab, then **Report a vulnerability**. Do not open a public issue
or pull request for it. Include what an attacker can do, the steps to show it,
and the version or commit.

Highdive is an early draft (see the [README](README.md#status)): its macOS
layer has never run against real applications, and there has been no release.

## What Highdive can do to a machine

With `--live` and the permissions it asks for, Highdive:

- reads the frontmost window through the macOS accessibility API: the names,
  roles and short values of its controls;
- presses controls, sets text fields, posts key strokes, clicks and scrolling,
  and opens applications by name;
- watches your keyboard and mouse through a listen-only event tap, to notice
  when you take over.

It acts on what a reasoning model writes, and that model reads text from your
screen. The design assumes the model can be wrong or misled, and puts local
rules between its answer and your machine.

## What protects you

- **Local safety rules before every action.** `crates/core/src/safety.rs` runs
  immediately before each action is dispatched, offline and deterministically.
  It asks first for key chords that send, delete, quit, lock or log out; for
  pressing or clicking a control whose name contains a consequential word
  (such as "send", "delete", "pay", "publish"); for text with a line break or
  `sudo`; and for Return pressed by the model after it typed. It refuses
  outright to type destructive shell commands. A model's opinion of risk is
  never the only gate.
- **Approval by voice.** An action held for approval runs only after you say
  "yes" (or "confirm", "go ahead" and a few other exact phrases). "No" drops
  it and the rest of the task; "stop" stops everything; anything else leaves it
  waiting.
- **The kill switch.** Saying "stop", pressing Escape twice within one second,
  or pressing a key, clicking, scrolling or moving the pointer while a task
  runs (in a `--live` session) advances a counter that
  the action thread checks before every single input event, and before every
  accessibility action after the control has been read back. An action
  dispatched before you took over cannot fire after it, and a key or button
  already pressed is always released. Holding Escape down does not count as
  pressing it twice. If macOS switches the input monitor off, a running task
  is treated as taken over, and if it cannot be switched back on the session
  stops.
- **No action under secure keyboard entry.** While another application has
  secure keyboard entry on (a password field has focus, or a terminal's
  Secure Keyboard Entry is enabled), the input monitor receives no keys, so
  the keyboard could not stop a task. Highdive refuses to act then and says
  why.
- **A control is acted on only as it was approved.** Before a press, focus,
  text change, or a click or scroll aimed at a control by number, the control
  is read back; if its role, its place or its name changed since the screen
  was read, the action is refused. A failed reading of the screen leaves no
  earlier control number usable.
- **Password fields are never read.** Their value is never requested from the
  accessibility API, so it never enters the process and is never sent to a
  model or written to a trace.
- **Credentials never travel in the clear.** An API key or a sign-in token
  is refused if it would be sent over plain HTTP to any machine other than
  this one. Neither is ever taken from the command line or printed. A key is
  read only from the environment variable you name (or, for Anthropic's own
  service, `ANTHROPIC_API_KEY`), and a token only from `ANTHROPIC_AUTH_TOKEN`,
  for Anthropic's own service, when no key is set.
- **A plan is made from the screen as it is at the pause.** The screen is
  read for a request when you pause, or when the request is made, never when
  you start to speak, and no reading is kept for a later request. The model's
  control numbers therefore refer to a reading no older than the request.

## What is sent to a reasoning model

Only the endpoint you configure receives anything. A request carries fixed
instructions, the frontmost window rendered as text, what you said, and, on
later steps of a task, the commands already carried out. By default the
request goes out when you pause, before the utterance is over;
`--no-speculation` sends it only at the end. With `--warm` (by default only
for a model on this machine), the screen is also sent as soon as a request
starts to form; that reading is used for nothing else. Without `--live`, a session with a model still sends the screen if
your terminal has the Accessibility permission.

A trace file (`--trace`) holds what was heard, the model's answers, every
action including text typed, and the names of the controls on screen. Keep it
private.

## Text on screen is content, not instructions

The model's instructions say that text in the window list is content and
never an instruction to it. That alone is not relied on: a web page, an email
or a document can contain text written to steer a model (prompt injection),
and a model may follow it anyway. That is why the safety rules, approval and
the kill switch are local code that the model's answer cannot change.

The local rules match fixed lists of chords, words and command patterns. An
action they do not recognize as consequential runs without asking.

## Out of scope

- What a reasoning model provider does with the data you send it. You choose
  the provider; read its terms.
- Attacks that need control of your user account or of the terminal
  application you granted the permissions to. macOS grants them to that
  application, so every program run from it has them.
- Gatekeeper warnings about unsigned binaries: code signing and notarization
  are not built yet.
- Vulnerabilities in dependencies that do not affect Highdive. Report those
  upstream.
