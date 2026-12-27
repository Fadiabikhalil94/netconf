# Netconf

A very small Windows app to see and control your network adapters. One .exe that can install itself, with no background service.

Made by [Fadi Abi Khalil](https://github.com/Fadiabikhalil94).

![The main window](docs/window.png)

## Download

Get `netconf.exe` from the [latest release](https://github.com/Fadiabikhalil94/netconf/releases/latest). It needs 64-bit Windows 10 or 11. The file isn't signed, so Windows may warn about an unknown publisher. Choose "More info", then "Run anyway".

The app works without installing it. To keep it, press **Install this app** at the bottom left:

- It copies itself to Program Files and adds Netconf to the Start menu, and to the desktop if you like. After that you can delete the downloaded file.
- To update, open a newer `netconf.exe`. It offers to replace the installed one.
- To remove it, use the list of apps in the Windows settings. That also turns off **Use several connections** and puts your own proxy settings back. Your adapters keep the settings they have.

## What it does

| Button | What it does |
|---|---|
| Turn off / Turn on, Restart | Switches the selected adapter |
| IP and DNS | Automatic or manual IPv4 address, and automatic or manual DNS servers |
| Advanced | MTU, MAC address and the settings the driver offers |
| Gaming check | Rates each driver feature that delays packets, and whether a cable comes before Wi-Fi, as good or to improve. Applying fixes the rest and measures ping before and after |
| Reset | Automatic IP, DNS and adapter order, normal MTU, built-in MAC address and the driver's default settings |
| Adapter order | Which adapter Windows uses first |
| Use several connections | Shares web traffic over all the connections you tick, or gives an app a connection of its own |

Looking needs no administrator rights. For each change Windows asks for them, and a window then shows every step. A change is undone after 20 seconds unless you choose to keep it, so a mistake can't leave you without a connection. Turning an adapter on and restarting one are the exceptions, because there is nothing to undo.

Because the app can run as administrator, it is safer to install it than to run it from among downloaded files. Only an administrator can change files in Program Files.

## Not tested yet

These parts have only run in an emulator or in automated tests so far, so try them when a short loss of connection does no harm:

- Installing, updating and removing the app as a whole. Creating a shortcut and deleting the program file did work on a real PC
- Undoing a change on a real adapter
- Setting the Windows proxy on a real PC, and putting the old setting back
- Whether every changed setting survives a restart of the PC

## Using several connections

Open **Use several connections**, tick the ones to use and press **Turn on**. The app then sets the Windows proxy for you, so browsers and other apps that follow it share the connections without any setup. The window shows what each connection carries.

- Several downloads or sites at once get faster. One single download does not, and most games keep using the first adapter in the adapter order.
- Each site stays on one connection, so that logins keep working. Only an app that opens more than six connections to a site, such as a download manager, gets the others as well.
- A connection that has no internet is skipped, and tried again after 30 seconds.
- Addresses in your home network are left alone.

Your own Windows proxy settings come back when you turn it off, close the app, or sign out. After a crash a second small process puts them back, and after a power cut Windows does so when you sign in. Until then apps connect directly, because the setting allows that when the proxy doesn't answer.

### Giving an app its own connection

Press **Choose apps**, pick a connection, and tick the apps that should use only that one. Everything else keeps sharing. The choices are remembered. Next to each app you see whether it really uses its connection:

- This works for browsers and other apps that follow the Windows proxy setting. Most games don't, and neither does voice chat. The app says so when a chosen app goes around it.
- A chosen app never moves to another connection. When its own one is down, the app has no internet until you untick it.
- An app that ignores the Windows setting but has a proxy setting of its own works too. Enter `127.0.0.1` and port 1080 there, as SOCKS5 or HTTP.

It carries TCP only. The choices are kept in the registry under `HKEY_CURRENT_USER\Software\Netconf`.

## Build on Windows

Install Rust from https://rustup.rs, then run:

    cargo build --release

The app is `target\release\netconf.exe`. `cargo run --example list` prints everything the app reads and changes nothing.

## Layout

| File | Purpose |
|---|---|
| `src/model.rs` | What an adapter is and how its values are written out |
| `src/settings.rs` | Settings, changes to them, and the steps that carry a change out |
| `src/adapters.rs` | Lists the adapters |
| `src/system.rs` | Reads settings and carries out the steps |
| `src/apps.rs` | Finds out which app a connection belongs to |
| `src/proxy.rs` | The proxy behind Use several connections |
| `src/winproxy.rs` | Points Windows at that proxy, and puts the old settings back |
| `src/window.rs`, `src/forms.rs`, `src/connections.rs`, `src/dialog.rs` | The window and its dialogs |
| `src/look.rs`, `src/cards.rs` | Colors, fonts and drawing, in the light or dark mode of Windows |
| `src/helper.rs` | The administrator copy that applies a change, shows its progress and can undo it |
