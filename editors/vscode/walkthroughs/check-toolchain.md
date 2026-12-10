# Check your toolchain

The Rossi extension drives two executables:

- **`rossi`** — the CLI used for import, export, build, validation, and formatting.
- **`eventb-language-server`** — powers live diagnostics, completion, and symbols.

The extension uses the copies on your `PATH` and, when one is missing,
downloads the release that matches its own version, so there is usually
nothing to install.

Run **Rossi: Check Toolchain** to confirm that the `rossi` CLI answers and
offers the commands the extension uses.

To use your own builds instead, point `rossi.tool.path` and
`rossi.languageServer.path` at the binaries in **Settings**.
