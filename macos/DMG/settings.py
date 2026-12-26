format = "UDZO"
files = [".build/Teleport.app"]
symlinks = {"Applications": "/Applications"}
icon = ".build/Teleport.app/Contents/Resources/AppIcon.icns"
background = "DMG/background.png"
window_rect = ((200, 160), (600, 320))
icon_size = 120
text_size = 13
# Align the icons with Orb and center the row including labels and Finder's status bar.
icon_locations = {"Teleport.app": (156, 112), "Applications": (444, 112)}
