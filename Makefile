# Use the hooks in .githooks: once per clone.
.PHONY: hooks
hooks:
	git config core.hooksPath .githooks
