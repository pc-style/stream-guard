<!-- The release workflow uses this text for every draft. Add what changed before publishing. -->

PII Guard shows a delayed copy of your screen with private text covered. Use it on its own or as a source in OBS.

## Install or update

**macOS 13 or newer, and Linux (x64)**

```sh
curl -fsSL https://install.pcstyle.dev/stream-guard.sh | bash
```

**Windows (x64)**, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/pc-style/stream-guard/main/install.ps1 | iex
```

The scripts check the download against `SHA256SUMS`, keep your old version until the new one is in place, and add the OBS plugin if you have OBS.

If Terminal on a Mac says "Possible malware, Paste blocked", that is macOS warning about any command copied from a website. Read [the script](https://github.com/pc-style/stream-guard/blob/main/install.sh) first if you want to be sure, then choose **Paste Anyway**.

## PII Guard is not signed by Apple or Microsoft

Both need a paid developer account. The commands above avoid the warnings below, which you get when you download the files here with a browser instead:

- **macOS 15 and newer** says that PII Guard was not opened. Choose **Done**, then go to System Settings > Privacy & Security, scroll down and choose **Open Anyway**.
- **macOS 13 and 14**: Control-click the app, choose **Open**, then **Open** again.
- **Windows** says "Windows protected your PC". Choose **More info**, then **Run anyway**.
- **Windows with Smart App Control on** blocks PII Guard however you install it, and allows no exceptions. PII Guard only runs there while Smart App Control is off.

## Permissions on macOS

PII Guard needs Accessibility to find private text, and Screen Recording to make the protected picture. From macOS 15 on, macOS asks you to confirm screen recording again about once a month. If it keeps asking although both are switched on, remove PII Guard from both lists with the minus button and open it again.
