from flask import Blueprint, Response, abort, request

from fonts.catalogue import font_file_for
from fonts.preview import DEFAULT_SAMPLE, render_preview

bp = Blueprint("fonts", __name__)


@bp.get("/fonts/<slug>/preview.png")
def preview(slug: str) -> Response:
    font_file = font_file_for(slug)
    if font_file is None:
        abort(404)
    sample = request.args.get("text", DEFAULT_SAMPLE)
    return Response(render_preview(font_file, sample), mimetype="image/png")
