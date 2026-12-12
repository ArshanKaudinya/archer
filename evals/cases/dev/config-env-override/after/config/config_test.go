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

func TestLoadAppliesTheEnvironment(t *testing.T) {
	t.Setenv("NOTIFY_DATABASE", "other.db")
	path := filepath.Join(t.TempDir(), "config.json")
	if err := os.WriteFile(path, []byte(`{"listen": ":8080", "database": "app.db"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	cfg, err := Load(path)
	if err != nil {
		t.Fatal(err)
	}
	if cfg.Listen != ":8080" || cfg.Database != "other.db" {
		t.Fatalf("got %+v", cfg)
	}
}

func TestWithEnvLeavesTheReceiverUnchanged(t *testing.T) {
	original := Config{Listen: ":8080"}
	changed := original.WithEnv(func(string) (string, bool) { return ":9090", true })
	if original.Listen != ":8080" || changed.Listen != ":9090" {
		t.Fatalf("original %+v, changed %+v", original, changed)
	}
}
