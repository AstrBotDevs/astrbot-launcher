# AstrBot Plugin for VS Code

Experimental language support for [AstrBot Python SDK plugins](https://github.com/AstrBotDevs/astrbot-plugin-sdk). The extension starts a local `astr dev plugin lsp` process over stdio for each matching workspace folder. No running AstrBot instance is required.

## Try it

1. Install an `astr` build with `astr dev plugin lsp`, plus uv and Python 3.12 or later. The first launch may download the pinned SDK and language server dependencies.
2. Install the VSIX using **Extensions → Install from VSIX**. If VS Code cannot find the right `astr`, set **AstrBot Plugin → Astr Path** (`astrbot.plugin.astrPath`) to its absolute path in user settings.
3. Open the folder containing the SDK plugin's `metadata.yaml` or `metadata.yml`. Only trusted local and remote filesystem workspaces are supported. For a remote workspace, install the CLI on the remote host.

To generate an example project, run `astr dev plugin init example --preset command --author demo --yes` and open `astrbot-plugin-example`.

- On a blank line inside the plugin class, type `@on.`, `@hooks.` or `@lifecycle.` and accept a completion. The editor adds an async method with typed parameters and any missing imports. Press Tab to move between placeholders. Completing a decorator above an existing method preserves that method. Hover over a decorator for its signature and required capability.
- The checker follows `self.context`, simple aliases and parameters annotated with `PluginContext` in the entrypoint file. For example, after `ctx = self.context`, a call to `ctx.models.chat(...)` flags a missing `models.chat` declaration unless it appears in `capabilities.required` or `capabilities.optional`. The editor never changes capability declarations automatically.
- In the manifest, use **Go to Definition** on `runtime.entrypoint` to open the Python class. Use **Trigger Suggest** after `- id: ` for known capability IDs.
- The **Problems** panel shows `astr` diagnostics. The server checks unsaved changes to the manifest, entrypoint, configuration schema and dependency files. Views and skills are checked on disk. The checker never imports your plugin or installs its dependencies.

The server complements Python language tooling. It checks SDK declarations in the configured entrypoint and cannot resolve arbitrary dynamic registrations. Opening a parent folder of several plugins does not scan for projects. Add each plugin root as a workspace folder.

If you change your CLI build, run **AstrBot: Restart Plugin Language Server**. For startup errors, check the **AstrBot Plugin** output channel and run `astr dev plugin lsp --help` in your terminal.

## Build locally

From this directory with Node.js 22+ and pnpm installed, run `pnpm install --frozen-lockfile` and `pnpm package`. The VSIX contains the client only. For development, run `pnpm build` and start VS Code with `code --extensionDevelopmentPath="$PWD" /path/to/plugin`.
