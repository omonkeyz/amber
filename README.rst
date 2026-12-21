.. image:: app/src-tauri/icons/icon.png
   :alt: Amber logo
   :width: 160px
   :align: center

=====
Amber
=====

A fast window for a folder of Markdown notes (such as an Obsidian vault), plus search tools
that AI agents can use. Built for very big vaults. Amber only reads your notes; it never
changes them.

`Download the latest version <https://github.com/omonkeyz/amber/releases/latest>`_

Install
=======

For Windows 10 or 11, 64-bit.

1. Open the `Releases page <https://github.com/omonkeyz/amber/releases/latest>`_ and download
   the file ending in ``-setup.exe``.
2. Run it. It installs for your user only and needs no administrator rights. The installer is
   not signed, so Windows may show "Windows protected your PC".
3. Start Amber and choose the folder with your notes.

To remove it: Settings > Apps > Amber > Uninstall.

In the window
=============

================  ===============================================
Keys              What they do
================  ===============================================
Ctrl O            Go to a note by name or topic
Ctrl Shift F      Search (put "quotes" around exact text)
Ctrl G            Graph of all notes and links
Ctrl T            New tab
Ctrl W            Close tab
================  ===============================================

Click the vault name at the bottom left to open another vault.

For AI agents
=============

The installer also adds a command line program, ``amber.exe``, next to the app (normally in
``%LOCALAPPDATA%\Amber``). It works as an MCP server too.

Claude Code, in PowerShell::

    claude mcp add --scope user amber -- "$env:LOCALAPPDATA\Amber\amber.exe" mcp

Command line::

    amber vault "C:\Notes"               choose the vault (the window uses the same one)
    amber search garden watering         best notes for a topic
    amber find weather station           notes by name or path
    amber grep "exact text"              add --regex for a pattern
    amber read "Weather station" --section Decisions
    amber backlinks Home
    amber recent --days 1
    amber                                list every tool

Add ``--json`` for machine-readable output, ``--in Projects,Guides`` to limit folders.

Where things are kept
=====================

Settings and the search index are in the folder ``.amber`` in your user folder. Deleting an
index is safe: it is built again. ``src/config.rs`` lists the optional settings.

Build it yourself
=================

Needs Rust, Node.js and the Microsoft C++ build tools::

    cd app
    npm install
    npx tauri build

The installer ends up in ``target\release\bundle\nsis``. Run the tests with ``cargo test``.

License
=======

Amber is open source under the MIT license: anyone may use, change and share it, also
commercially, as long as the copyright notice stays with it. See the file ``LICENSE``.
