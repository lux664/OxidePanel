# Security

## Report a problem

Please do not open a public issue for a security problem.

Open the repository's **Security** tab and click **Report a vulnerability**.
Only the maintainers can see the report. Include the OxidePanel version, the
Windows version, the steps, and what an attacker could gain. Leave out real
passwords, tokens and Wi-Fi keys.

## Supported versions

Only the latest version gets fixes.

## How administrator rights work

The window always runs without administrator rights. The first change that needs
them starts a separate helper program, and Windows shows its permission prompt.
The helper stays until OxidePanel closes.

- The two programs talk over a local named pipe with a random name. Remote
  connections are refused, and each side checks the other before any request.
- The helper accepts only a fixed, typed set of requests and checks every value.
  No request carries an arbitrary path, registry key or command line. The one
  exception is the value of a machine-wide environment variable, such as `PATH`.
- The helper never writes per-user settings. The window does that itself.
- The helper starts only from a folder that only administrators can write to. This
  is why the portable copy cannot make administrator changes.

**Known limit:** a harmful program already running under your account could take
control of the window and use a running helper. It would be held to the same fixed
set of requests, but some of those are powerful. Changing `PATH`, for example,
can affect which programs other software runs.

The full design is in
[docs/design/elevated-helper.md](docs/design/elevated-helper.md). The exception
for environment variables is in
[docs/design/protocol-6.md](docs/design/protocol-6.md).

## Builds are unsigned

Release files have no code signature yet. Windows SmartScreen may warn you, and
the permission prompt says "Unknown publisher". Download only from this
repository's [Releases page](../../releases) and compare the SHA-256 with
the one listed there:

```
certutil -hashfile <file> SHA256
```
