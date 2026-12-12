CATALOGUE = {
    "garamond": "EBGaramond-Regular.ttf",
    "inter": "Inter-Regular.ttf",
    "plex-mono": "IBMPlexMono-Regular.ttf",
}


def font_file_for(slug: str) -> str | None:
    return CATALOGUE.get(slug)
