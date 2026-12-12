import re
from urllib.parse import urlparse
from urllib.request import Request, urlopen

MAX_BYTES = 512 * 1024
TITLE = re.compile(rb"<title[^>]*>(.*?)</title>", re.IGNORECASE | re.DOTALL)


class PreviewError(Exception):
    pass


def fetch_preview(url):
    parts = urlparse(url)
    if parts.scheme not in ("http", "https"):
        raise PreviewError("only http and https links have previews")
    request = Request(url, headers={"User-Agent": "chat-preview/1.0"})
    with urlopen(request, timeout=5) as response:
        body = response.read(MAX_BYTES)
    match = TITLE.search(body)
    title = match.group(1).decode("utf-8", "replace").strip() if match else parts.netloc
    return {"url": url, "title": title}
