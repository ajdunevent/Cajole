<p align="center">
  <img src="data/icons/hicolor/scalable/apps/net.dunevent.Cajole.svg" width="128" alt="Cajole icon">
</p>

# Cajole

A gentle, mobile-first alarm clock for GNOME and Phosh

Alarms can ramp up the volume, vibration, and screen brightness instead of
starting at full strength, and can be dismissed from a notification before
they ring.

## Screenshots

<p align="center">
  <img src="docs/screenshots/alarms.png" width="250" alt="Alarms with their sound, vibration, glow, and gentle wake at a glance">
  <img src="docs/screenshots/ringing.png" width="250" alt="The ring screen in dark mode">
  <img src="docs/screenshots/edit.png" width="250" alt="Editing an alarm">
</p>

<p align="center">
  <img src="docs/screenshots/ringing-landscape.png" width="428" alt="The ring screen in landscape">
</p>

<p align="center">
  <img src="docs/screenshots/gentle-wake.png" width="250" alt="Volume, vibration, and screen glow, each with its own ramp">
  <img src="docs/screenshots/holiday-mode.png" width="250" alt="Choosing which alarms Holiday Mode pauses">
  <img src="docs/screenshots/sounds.png" width="250" alt="Downloading alarm sounds">
</p>

## Features

- Early-dismissal notification before an alarm rings
- Gentle wake: volume, vibration, and screen brightness each ramp from a start
  level to an end level over a set time, or hold one level
- Holiday Mode: pause regular alarms for a date range and add temporary
  alarms that delete themselves afterwards
- Expansive library of downloadable alarm sounds and custom sound files
- Per-alarm audio destination

## Install

### Flatpak (recommended)

| <a href="https://ajdunevent.github.io/AJHub/"><picture><source media="(prefers-color-scheme: dark)" srcset="https://ajdunevent.github.io/AJHub/badges/button-dark.svg"><img src="https://ajdunevent.github.io/AJHub/badges/button-light.svg" alt="AJHub, published with FrogPak" height="48"></picture></a> | <a href="https://furihub.github.io/repo/"><picture><source media="(prefers-color-scheme: dark)" srcset="https://furihub.github.io/repo/badges/button-dark.svg"><img src="https://furihub.github.io/repo/badges/button-light.svg" alt="FuriHub, published with FrogPak" height="48"></picture></a> |
| --- | --- |
| x86_64 & aarch64 | aarch64 only |

## Permissions

| Permission | Used for |
| --- | --- |
| `--share=network` | Downloading alarm sounds |
| `--share=ipc`, `--socket=wayland`, `--socket=fallback-x11`, `--device=dri` | Display |
| `--socket=pulseaudio` | Alarm sound and volume |
| `--system-talk-name=org.freedesktop.login1` | Screen lock state and brightness |
| `--system-talk-name=de.seath.Waked` | Waking the phone from suspend for an alarm |
| `--talk-name=org.sigxcpu.Feedback` | Vibration |
| `--talk-name=org.mpris.MediaPlayer2.*` | Pausing media when an alarm rings |
| `--talk-name=org.gnome.Mutter.DisplayConfig` | Screen power state |
| `--talk-name=org.gnome.Shell.Brightness` | Undimming the screen |
| `--talk-name=org.gnome.Mutter.IdleMonitor` | Detecting activity after an alarm |
| `--talk-name=org.gnome.SessionManager` | Inhibiting idle while an alarm rings |
| `--talk-name=org.gnome.SettingsDaemon.Power` | Automatic brightness |
| `--talk-name=ca.desrt.dconf`, `--filesystem=xdg-run/dconf`, `--filesystem=~/.config/dconf:ro` | Reading and restoring the automatic brightness setting |

## Feedback and support

Bugs and ideas are welcome in the [issue tracker](https://dev.dunevent.net/aj/Cajole/issues). If you would like to support the work, [donations](https://dunevent.net/donate) are appreciated.

## AI Disclaimer

This project has relied extensively on AI-assisted development, primarily Anthropic's Claude (various models), under human direction and manual testing.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

Cajole bundles no sounds. The sound manager can download optional sounds from
GNOME Clocks, the Android Open Source Project, KDE Ocean, and KDE Plasma
Mobile, each under its own license.
