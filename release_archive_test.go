package jactionlint

import (
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"go.yaml.in/yaml/v4"
)

// A package.json in a release archive makes installers such as pnpm take it as the manifest of the package, so no command
// is linked. The website in docs/ has one, next to the Markdown guides which the archives do carry.
func TestReleaseArchivesHaveNoPackageManifest(t *testing.T) {
	b, err := os.ReadFile(".goreleaser.yaml")
	if err != nil {
		t.Fatal(err)
	}
	var config struct {
		Archives []struct {
			Files []string `yaml:"files"`
		} `yaml:"archives"`
	}
	if err := yaml.Unmarshal(b, &config); err != nil {
		t.Fatal(err)
	}
	if len(config.Archives) == 0 {
		t.Fatal("no archives in .goreleaser.yaml")
	}
	for _, a := range config.Archives {
		// Without a list GoReleaser has defaults of its own, which this test knows nothing about
		if len(a.Files) == 0 {
			t.Fatal("an archive lists no files")
		}
		for _, pattern := range a.Files {
			matches, err := filepath.Glob(filepath.FromSlash(pattern))
			if err != nil {
				t.Fatalf("pattern %q: %v", pattern, err)
			}
			for _, m := range matches {
				err := filepath.WalkDir(m, func(p string, d fs.DirEntry, err error) error {
					if err == nil && d.Name() == "package.json" {
						t.Errorf("%q in .goreleaser.yaml packs %s", pattern, filepath.ToSlash(p))
					}
					return err
				})
				if err != nil {
					t.Fatal(err)
				}
			}
		}
	}
}
