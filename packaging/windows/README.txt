Polter for Windows
==================

Requirements: Windows 10 version 1903 or later, or Windows 11, 64-bit (x86_64). Tailscale for
Windows for connections over your tailnet.

Install: unzip anywhere you like (for example %LOCALAPPDATA%\Programs\Polter) and start
Polter.exe. No administrator rights are needed. Settings are kept in %APPDATA%\Polter and
are readable by your user only.

First start: this build is not code signed, so Microsoft Defender SmartScreen shows "Windows
protected your PC". Choose "More info", then "Run anyway". Check the SHA-256 of the zip against
the .sha256 file published with it first:

    certutil -hashfile Polter-<version>-windows-x86_64.zip SHA256

Start at sign-in: run "Polter autostart on" in a command prompt in its folder. It adds an
entry for your user only (Settings > Apps > Startup lists it, and you can turn it off there or
with "Polter autostart off").

Firewall: Polter never changes the Windows Firewall. Connections over Tailscale need nothing.
For direct connections on your local network, allow Polter when Windows asks, for private
networks only, or add the rule yourself in an administrator command prompt:

    netsh advfirewall firewall add rule name="Polter" dir=in action=allow program="C:\path\to\Polter.exe" enable=yes profile=private

Limits of this version:
- Polter runs as your user, not as a service. It cannot show or control the sign-in screen,
  Ctrl+Alt+Del or UAC prompts (the secure desktop), and it starts only after you sign in.
  While one of those is on screen, the viewer is told that input is blocked.
- Windows also blocks input to programs that run as administrator, unless Polter is started
  as administrator too. The viewer is told when this happens.
