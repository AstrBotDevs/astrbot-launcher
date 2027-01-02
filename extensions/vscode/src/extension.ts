import { isAbsolute } from 'node:path';
import * as vscode from 'vscode';
import { LanguageClient, TransportKind } from 'vscode-languageclient/node';

const clients: { client: LanguageClient; watcher: vscode.FileSystemWatcher }[] = [];
let lifecycle = Promise.resolve();

async function isPlugin(folder: vscode.WorkspaceFolder): Promise<boolean> {
  if (folder.uri.scheme !== 'file') return false;
  for (const filename of ['metadata.yaml', 'metadata.yml']) {
    const uri = vscode.Uri.joinPath(folder.uri, filename);
    try {
      const stat = await vscode.workspace.fs.stat(uri);
      if (stat.type !== vscode.FileType.File || stat.size > 1024 * 1024) return false;
      const contents = new TextDecoder().decode(await vscode.workspace.fs.readFile(uri));
      return (
        /(?:^|[{,])\s*api:\s*['"]?sdk\b/m.test(contents) ||
        (/^name:\s*['"]?astrbot_plugin_/m.test(contents) &&
          /^schema_version:\s*['"]?2\b/m.test(contents))
      );
    } catch (error) {
      if (!(error instanceof vscode.FileSystemError && error.code === 'FileNotFound')) throw error;
    }
  }
  return false;
}

async function stop() {
  await Promise.all(
    clients.splice(0).map(({ client, watcher }) => {
      watcher.dispose();
      return client.dispose();
    })
  );
}

async function start(folder: vscode.WorkspaceFolder, executable: string) {
  const baseUri = folder.uri.toString();
  const inputs = [
    '**/*.py',
    '{metadata.yaml,metadata.yml,config.schema.json,_conf_schema.json,pyproject.toml,requirements.txt}',
  ];
  const watcher = vscode.workspace.createFileSystemWatcher(
    new vscode.RelativePattern(
      folder,
      '{**/*.py,metadata.yaml,metadata.yml,config.schema.json,_conf_schema.json,pyproject.toml,requirements.txt,README.md,views/**,skills/**}'
    )
  );
  const client = new LanguageClient(
    `astrbot.plugin.${folder.index}`,
    `AstrBot Plugin (${folder.name})`,
    {
      command: executable,
      args: ['dev', 'plugin', 'lsp', '--project', folder.uri.fsPath],
      transport: TransportKind.stdio,
      options: { shell: false },
    },
    {
      workspaceFolder: folder,
      documentSelector: inputs.map((pattern) => ({
        scheme: 'file',
        pattern: { baseUri, pattern },
      })),
      synchronize: { fileEvents: watcher },
      initializationFailedHandler: () => false,
    }
  );
  clients.push({ client, watcher });
  await client.start();
}

async function restart(manual = false) {
  await stop();
  const executable = vscode.workspace
    .getConfiguration('astrbot.plugin')
    .get('astrPath', 'astr')
    .trim();
  if (executable !== 'astr' && !isAbsolute(executable)) {
    throw new Error('Set astrbot.plugin.astrPath to an absolute executable path or astr.');
  }
  for (const folder of vscode.workspace.workspaceFolders ?? []) {
    if (await isPlugin(folder)) await start(folder, executable);
  }
  if (manual && clients.length === 0) {
    void vscode.window.showInformationMessage(
      'Open the folder containing an AstrBot SDK metadata.yaml or metadata.yml file.'
    );
  }
}

function reload(manual = false) {
  lifecycle = lifecycle
    .then(() => restart(manual))
    .catch((error) => {
      void vscode.window.showErrorMessage(
        `AstrBot Plugin could not start. Check astrbot.plugin.astrPath and run astr dev plugin lsp --help. ${error.message}`
      );
    });
  return lifecycle;
}

export function activate(context: vscode.ExtensionContext) {
  context.subscriptions.push(
    vscode.commands.registerCommand('astrbot.plugin.restart', () => reload(true)),
    vscode.workspace.onDidChangeWorkspaceFolders(() => reload()),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration('astrbot.plugin.astrPath')) void reload();
    })
  );
  return reload();
}

export async function deactivate() {
  await lifecycle;
  await stop();
}
