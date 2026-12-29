---
name: power-saver
description: Put an Omarchy laptop into a low-power, dim-screen setup, fix apps that stay on the old theme, and restore the normal setup later. Use when the user is on battery without an outlet, asks for power-saver mode, or cannot read a dark theme at low brightness.
---

# Power Saver

Use the `omarchy` skill for desktop commands and the `herdr` skill for Herdr
configuration.

## 1. Record the Starting State

Show the user these values so you can restore them later:

```bash
omarchy battery status
powerprofilesctl get
brightnessctl -m
omarchy theme current
hyprctl monitors -j | jq '.[] | {name, width, height, refreshRate}'
omarchy hyprland toggle enabled no-animations && echo "animations off" || echo "animations on"
```

## 2. Enter

Skip anything the user has already set.

```bash
omarchy powerprofiles set battery power-saver
omarchy brightness display 30%
omarchy theme set flexoki-light
```

- Omarchy remembers the battery profile and applies it whenever the laptop is
  unplugged.
- 30% is a starting point. Go as low as the user can read.
- The light theme is for legibility. Do not promise that it saves power: an LCD
  backlight draws about the same for dark and light pixels, and an OLED panel
  draws more for light ones.

Two more settings might help. Offer them as experiments:

```bash
# Use a mode listed in `hyprctl monitors`. Omarchy saves this choice.
omarchy hyprland monitor resolution 2496x1664@60
omarchy toggle animations off   # also turns off blur and shadows
```

## 3. Keep the Load Low

- Work in the terminal and close browser tabs that play video or keep updating.
- Run heavy builds and tests on another machine or in CI.
- Avoid polling loops and extra parallel agents.

Do not close the user's apps or stop their processes without asking.

## 4. Fix Apps Still on the Old Theme

Find what sets the leftover colors before restarting anything. If the terminal
background changed but a menu inside it did not, the program drawing that menu
has its own theme.

Herdr is one example. A named theme such as `nord` keeps its menus dark after the
terminal turns light. In `~/.config/herdr/config.toml`, use the terminal's own
palette instead, so Herdr follows every `omarchy theme set`:

```toml
[theme]
name = "terminal"
auto_switch = false

# Selected-row text. Omarchy sets ANSI black to the theme background.
[theme.custom]
surface_dim = "black"
```

Do not rely on `auto_switch` without testing it. It trusts the light or dark mode
the terminal reports, and Ghostty 1.4.0+omarchy.2 reported light under both light
and dark themes, which put light menus in a dark terminal.

Check the file, then reload from inside Herdr. Agents keep running:

```bash
herdr config check
herdr server reload-config
```

If the menus are still dark, have the user run Herdr's `reload_config` key
binding, `prefix+shift+r` by default. Detaching and reattaching is the last
resort.

For dim text in any app, aim for a contrast ratio of at least 4.5:1. Nord's dim
gray in Herdr is about 1.7:1, which is why it disappears at low brightness.

## 5. Check

Run the commands from step 1 again. Open one menu in each app the user relies on
and ask whether the faintest text is readable. After a theme fix, switch to a dark
theme and back once, because a fix can look right in only one direction.

Do not judge a setting by one wattage reading. On one Snapdragon laptop the
sensor sometimes held one value for over 20 seconds, and readings on a mostly idle
machine ran from 5.5 W to 21 W. Comparisons of 60 Hz with 120 Hz, and of
animations on with off, were inconclusive there. To compare settings, leave the
machine idle, collect several distinct readings for each one, and alternate
between them.

## 6. Leave

Restore the values from step 1: theme, brightness, refresh rate, and animations.
Omarchy switches to its saved AC profile when power is connected. To change the
battery profile back, run
`omarchy powerprofiles set battery <recorded-profile>`.
