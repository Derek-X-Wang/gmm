EXPERIMENTAL READ-ONLY MO2 PROFILE VIEWER (ONE-TIME WINDOWS PACKAGE)
====================================================================

What this package does
- Reads only the one Mod Organizer 2 (MO2) instance folder and one profile
  name that you explicitly enter.
- Writes nothing, installs nothing, touches no registry or network, and
  discovers or guesses nothing.
- Prints saved profile lists (managed mods, entries MO2 does not manage,
  plugin on/off, plugin load order, and unchecked items) as plain text.
- On refusal, prints one fixed sentence with no path and no name.

Files in this package
- mo2_readonly.exe      Standalone Windows x64 read-only viewer executable.
- run-mo2-readonly.cmd  Double-click launcher (delegates to the PowerShell
                        launcher without expanding user input in cmd.exe).
- run-mo2-readonly.ps1  Launcher that requires explicit instance and profile
                        values and passes them as literal arguments.
- README.txt            These plain-text instructions.
- LICENSE               GNU General Public License v3.0 (GPL-3.0-or-later).
- SOURCE_REVISION.txt   Exact repository, git commit/tree revision, and
                        SHA-256 digests of the packaged files.

Verify before running (optional, recommended)
Run in PowerShell inside the extracted folder and compare against
SOURCE_REVISION.txt:

  Get-FileHash -LiteralPath .\mo2_readonly.exe -Algorithm SHA256

How to run
1. Extract the ZIP archive into an ordinary local folder.
2. Close Mod Organizer 2 before reading the profile.
3. Choose either interactive or command-line execution:

   Interactive (double-click):
   - Double-click run-mo2-readonly.cmd.
   - Because this experimental executable is unsigned, Windows SmartScreen
     may prompt before running it.
   - Enter the exact MO2 instance folder path (the folder containing
     ModOrganizer.ini) without surrounding quotes and without a trailing
     backslash, e.g.:
       Portable instance: C:\Games\MO2
       Global instance:   %LOCALAPPDATA%\ModOrganizer\<InstanceName>
         (enter the expanded full path on disk, not the %LOCALAPPDATA% text)
   - Enter the exact profile name.

   Command line (PowerShell):
     powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\run-mo2-readonly.ps1 -InstancePath "<full path>" -ProfileName "<name>"

   Direct executable:
     .\mo2_readonly.exe --instance "<full path>" --profile "<name>"

Privacy
- Output contains your local mod and plugin names. Keep the output private;
  do not paste full lists, paths, or screenshots into public issues or logs.

Known limits that cause refusal
- Non-ASCII or localized names, or names containing '~'.
- Symlinks, junctions, or hardlinks in the instance, profile, or list files.
- Redirected profiles, mods, or overwrite folders in ModOrganizer.ini.
- Games other than Skyrim Special Edition or Fallout 4.
- Instance path spelling/casing that differs from disk, or a trailing slash.
- Files changing while being read (close MO2 and retry).

License and source
- Licensed under GPL-3.0-or-later (see LICENSE).
- Exact matching source revision is recorded in SOURCE_REVISION.txt.

Retention and recall note
- This package is generated once on demand as a 7-day GitHub Actions
  artifact on the public repository (download requires GitHub login).
- Deleting the artifact or letting the 7-day retention expire prevents
  future downloads from GitHub Actions, but cannot recall copies already
  downloaded. The executable is offline and has no remote kill switch.
