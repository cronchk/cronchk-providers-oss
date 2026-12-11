# Development commands for the cronchk provider catalog.
# Run `make help` to see the targets.

COMPOSE := docker compose -f compose.yml

.PHONY: help fmt fmt-check lint deps-check test check mail-up mail-down

help: ## Show the targets.
	@grep -E '^[a-z-]+:.*## ' $(MAKEFILE_LIST) | awk -F ':.*## ' '{printf "  %-12s %s\n", $$1, $$2}'

fmt: ## Format the code.
	cargo fmt --all

fmt-check: ## Check the code format.
	cargo fmt --all -- --check

lint: ## Run clippy. Warnings are errors.
	cargo clippy --all-targets -- -D warnings

deps-check: ## Fail if a crate brings in aws-lc-rs. The catalog uses the ring crypto provider only.
	@scripts/deps-check.sh

test: mail-up ## Start Mailpit if necessary, then run the tests with cargo nextest.
	cargo nextest run --no-tests=pass

check: fmt-check lint deps-check test ## Run all checks.

mail-up: ## Start Mailpit (SMTP 1026, web and API 8026) for the email provider tests.
	$(COMPOSE) up -d --wait

mail-down: ## Stop Mailpit.
	$(COMPOSE) down
