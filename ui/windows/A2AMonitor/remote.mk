# Run from the repository root. Only the WinUI source tree crosses SSH.
WINDOWS_SSH ?= $(shell git config --local --get codetether.windowsSSH)
WINDOWS_SSH_OPTIONS = -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=8
WINDOWS_DIR = ui/windows/A2AMonitor
WINDOWS_PROJECT = $(WINDOWS_DIR)/A2AMonitor
# Keep SSH from consuming subsequent file events on the inotify pipe.
WINDOWS_REMOTE = ssh -n $(WINDOWS_SSH_OPTIONS) "$(WINDOWS_SSH)"
WINDOWS_CONTROL = $(WINDOWS_REMOTE) 'powershell.exe -NoProfile -NonInteractive -File A2AMonitor-dev\RemoteDev.ps1 $(patsubst windows-%,%,$@)'

.PHONY: dev-windows windows-start windows-sync windows-reload windows-status windows-stop windows-upload windows-host
windows-host:
	@test -n "$(WINDOWS_SSH)" || { echo 'Set WINDOWS_SSH=user@host or git config --local codetether.windowsSSH user@host'; exit 1; }

windows-upload: windows-host
	@mkdir -p $(WINDOWS_PROJECT)/obj
	@cd $(WINDOWS_PROJECT) && find . \( -name bin -o -name obj -o -name .vs \) -prune -o \
		-type f \( -name '*.cs' -o -name '*.xaml' -o -name '*.csproj' -o -name app.manifest \
		-o -path './Assets/*' -o -path './Properties/launchSettings.json' \) -print0 | \
		tar -czf obj/windows-dev.tar.gz --null -T -
	@$(WINDOWS_REMOTE) 'if not exist A2AMonitor-dev mkdir A2AMonitor-dev'
	@scp $(WINDOWS_SSH_OPTIONS) $(WINDOWS_DIR)/RemoteDev.ps1 $(WINDOWS_PROJECT)/obj/windows-dev.tar.gz "$(WINDOWS_SSH):A2AMonitor-dev/"

windows-start windows-sync: windows-upload
windows-reload windows-status windows-stop: windows-host
windows-start windows-sync windows-reload windows-status windows-stop:
	@$(WINDOWS_CONTROL)

dev-windows: SHELL := /bin/bash
dev-windows: ## Launch the remote WinUI desktop and sync local saves
	@command -v inotifywait >/dev/null || { echo 'Install inotify-tools for live sync'; exit 1; }
	@$(MAKE) --no-print-directory windows-start
	@echo 'Watching Windows sources. Ctrl+C ends sync. make windows-stop ends the remote session.'
	@inotifywait -qmr -e close_write,moved_to,moved_from,delete \
		--include '(\.(xaml|cs|csproj|manifest)|/Assets/.*|/launchSettings\.json)$$' \
		@$(WINDOWS_PROJECT)/bin @$(WINDOWS_PROJECT)/obj $(WINDOWS_PROJECT) | \
		while read -r event; do \
			while read -rt 0.4 event; do :; done; \
			$(MAKE) --no-print-directory windows-sync || echo 'Sync failed. Retry with make windows-sync.'; \
		done
