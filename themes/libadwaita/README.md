# Bundled Sweet, Ant, and Space libadwaita overlays

These files let Vela color libadwaita widgets using the Sweet, Ant, and Space theme
palettes without requiring a theme repository at runtime.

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

The Sweet files are generated from the installed Sweet variants. The Ant files
are generated from the EliverLara `Ant`, `Ant-Nebula`, and `Ant-Bloody` GTK4
theme sources. The Space files are generated from the `Space-light` and
`Space-dark` branches. They are kept here so Vela works without a separate
theme repository.
