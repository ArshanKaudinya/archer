from flask import Blueprint, Response, abort

from fonts.catalogue import font_file_for
from fonts.preview import render_preview

bp = Blueprint("fonts", __name__)


@bp.get("/fonts/<slug>/preview.png")
def preview(slug: str) -> Response:
    font_file = font_file_for(slug)
    if font_file is None:
        abort(404)
    return Response(render_preview(font_file), mimetype="image/png")
