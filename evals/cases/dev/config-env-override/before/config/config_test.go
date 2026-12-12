package config

import (
	"os"
	"path/filepath"
	"testing"
)

func TestLoadReadsTheFile(t *testing.T) {
	path := filepath.Join(t.TempDir(), "config.json")
	if err := os.WriteFile(path, []byte(`{"listen": ":8080", "database": "app.db"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	cfg, err := Load(path)
	if err != nil {
		t.Fatal(err)
	}
	if cfg.Listen != ":8080" || cfg.Database != "app.db" {
		t.Fatalf("got %+v", cfg)
	}
}
