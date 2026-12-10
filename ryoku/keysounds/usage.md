# Key sounds

A sound on every key press, in every app, through Hyprland's `keysounds`
plugin.

It is not installed by default. Turn it on when you want it.

## Turn it on

1. Open **Redku Hub → Plugins**.
2. Install **Key sounds**. The install runs in a terminal (it asks for your
   password), and the plugin loads straight away so keys sound before your next
   login.
3. Once it is installed, its settings live on the same **Plugins** page.

## Settings

- **Play a sound on every key press** - switch it off to silence it without
  uninstalling.
- **Sound profile** - which switch you hear. Eleven ship, and any pack you import
  joins the list.
- **Volume** - how loud, relative to how the samples were recorded.
- **Key release sound** - a softer sample on the way up as well.

A change applies within a second of saving; no relogin.

## Add a profile

Any pack from [mechvibes.com](https://mechvibes.com) (a folder with
`config.json`) becomes a profile:

```
redku-keysounds-import ~/Downloads/MyPack
```

It lands under `~/.local/share/redku/keysounds/` and shows up in the profile
list. Needs `ffmpeg`. A profile of yours shadows a shipped one of the same name.

## Turn it off

The switch above silences it and keeps it installed. To remove it completely,
uninstall the plugin from the **Plugins** page.
