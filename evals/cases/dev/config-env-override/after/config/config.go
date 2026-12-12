package config

import (
	"encoding/json"
	"fmt"
	"os"
)

type Config struct {
	Listen   string `json:"listen"`
	Database string `json:"database"`
}

// Load reads the config file at path, then applies the environment's overrides.
func Load(path string) (Config, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return Config{}, fmt.Errorf("read config %s: %w", path, err)
	}
	var cfg Config
	if err := json.Unmarshal(data, &cfg); err != nil {
		return Config{}, fmt.Errorf("parse config %s: %w", path, err)
	}
	return cfg.WithEnv(os.LookupEnv), nil
}

// WithEnv returns a copy of c with each setting that lookup finds replaced:
// NOTIFY_LISTEN for Listen and NOTIFY_DATABASE for Database.
func (c Config) WithEnv(lookup func(string) (string, bool)) Config {
	if listen, ok := lookup("NOTIFY_LISTEN"); ok {
		c.Listen = listen
	}
	if database, ok := lookup("NOTIFY_DATABASE"); ok {
		c.Database = database
	}
	return c
}
