# Bundled Sweet and Space libadwaita overlays

These files let Vela color libadwaita widgets using the Sweet and Space theme
palettes without requiring a theme repository at runtime.

Layout:

```text
themes/libadwaita/<theme-variant>/light.css
themes/libadwaita/<theme-variant>/dark.css
```

`Sweet-Dark`, `Sweet-Ambar-Blue-Dark`, and `Sweet-mars` are dark-only variants
and only provide `dark.css`.

Vela selects an overlay from GNOME’s current `gtk-theme` name and light/dark
color scheme when no manual Theme file is selected. A user can override a
bundled variant by placing a file at:

```text
~/.local/share/themes/<gtk-theme>/libadwaita/light.css
~/.local/share/themes/<gtk-theme>/libadwaita/dark.css
```

The Sweet files are generated from the installed Sweet variants. The Space-dark
overlay is generated from the Space repository’s `dark` branch. They are kept
here so Vela works without a separate theme repository.
