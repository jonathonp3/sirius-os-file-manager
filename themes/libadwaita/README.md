# Bundled Sweet libadwaita overlays

These files let Vela color libadwaita widgets using the Sweet theme palettes
without requiring the Sweet repository at runtime.

Layout:

```text
themes/libadwaita/<Sweet-variant>/light.css
themes/libadwaita/<Sweet-variant>/dark.css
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

The bundled files are generated from Sweet’s installed GTK4 theme palettes.
They are kept here so Vela works without a separate theme repository.
