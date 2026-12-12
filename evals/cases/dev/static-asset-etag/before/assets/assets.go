package assets

import (
	"embed"
	"mime"
	"net/http"
	"path"
)

//go:embed static
var static embed.FS

// Handler serves the embedded files under /static/.
func Handler() http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		content, err := static.ReadFile(path.Join("static", path.Base(r.URL.Path)))
		if err != nil {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", mime.TypeByExtension(path.Ext(r.URL.Path)))
		w.Write(content)
	})
}
