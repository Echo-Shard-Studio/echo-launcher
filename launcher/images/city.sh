#!/bin/bash
# Draws city.webp: ./city.sh "<Bare Bones 1.21.11.zip>" [width height samples]
# The textures belong to RobotPantaloons, all rights reserved: never commit them, and get a licence before releasing the picture.
set -e
here=$(dirname "$(realpath "$0")"); work=$(mktemp -d "$HOME/.cache/city.XXXX"); trap 'rm -r "$work"' EXIT
mkdir "$work/tex"; unzip -qo "$1" -d "$work/pack"; cp "$here/city.py" "$work"
for name in $(grep -oE '"(sculk|deepslate|cobbled|polished|chiseled|cracked|reinforced|soul)[a-z_]*"' "$here/city.py" | tr -d '"' | sort -u); do
  convert "$work/pack/assets/minecraft/textures/block/$name.png" -crop 16x16+0+0 +repage "PNG32:$work/tex/$name.png"
done
for skin in a:kai b:zuri c:efe; do
  convert "$work/pack/assets/minecraft/textures/entity/player/wide/${skin#*:}.png" "PNG32:$work/tex/skin_${skin%:*}.png"
done
flatpak run --filesystem="$work" org.blender.Blender -b --factory-startup -P "$work/city.py" -- "$work" "$work/out.png" "${2:-2400}" "${3:-1600}" "${4:-256}"
convert "$work/out.png" -quality 92 "${OUT:-$here/city.webp}"
