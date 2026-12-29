# Editor support

Minimal syntax highlighting for `.cn` files.

## VS Code

The extension is in `editors/vscode/`.

Quick local install (copy the folder into the VS Code extensions directory):

```bash
mkdir -p ~/.vscode/extensions
cp -r editors/vscode ~/.vscode/extensions/cune-26.1.1
```

Restart VS Code, then open any `.cn` file.

You can also test it without installing:

```bash
code --extensionDevelopmentPath="$PWD/editors/vscode" examples/hello.cn
```

## Neovim

Neovim can use the Vim filetype, syntax and ftplugin files in `editors/vim/`.
Add the folder to `runtimepath` in `init.lua`:

```lua
vim.opt.runtimepath:append("/path/to/cune/editors/vim")
```

Restart Neovim and open a `.cn` file. The filetype detection is in
`editors/vim/ftdetect/cune.vim`, the syntax in `editors/vim/syntax/cune.vim`
and comments/commentstring in `editors/vim/ftplugin/cune.vim`.

If your Neovim runs `filetype` before adding the runtime path, also add:

```lua
vim.filetype.add({ extension = { cn = "cune" } })
```

## Vim

Copy `editors/vim/*` into `~/.vim/` (or add `editors/vim` to `runtimepath`):

```bash
cp -r editors/vim/* ~/.vim/
```
