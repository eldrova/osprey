# dmgbuild settings for the Osprey DMG. scripts/make-dmg.sh passes app, background and volume.
# The window is 660 x 420 points; assets/dmg/background.html draws the arrow and the help text
# around the two icon places below, so change them together.
import os.path

application = defines["app"]  # noqa: F821 (dmgbuild defines it)
appname = os.path.basename(application)

volume_name = defines.get("volume", "Osprey")  # noqa: F821
format = "UDZO"
compression_level = 9
filesystem = "HFS+"

files = [application]
symlinks = {"Applications": "/Applications"}
hide_extension = [appname]

background = defines["background"]  # noqa: F821
window_rect = ((200, 140), (660, 420))
default_view = "icon-view"
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
include_icon_view_settings = True
include_list_view_settings = False

arrange_by = None
grid_offset = (0, 0)
grid_spacing = 100
scroll_position = (0, 0)
label_pos = "bottom"
text_size = 13
icon_size = 128
icon_locations = {
    appname: (165, 200),
    "Applications": (495, 200),
}
