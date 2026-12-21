import SwiftUI

/// Emergency tenant session kill switch matching the web dashboard's
/// `TenantSessionControl` (`/v1/tenants/me/kill-switch`).
struct TenantSessionControlCard: View {
    @EnvironmentObject private var viewModel: MonitorViewModel
    @State private var showingConfirmation = false

    private var state: TenantKillSwitchState? { viewModel.killSwitchState }
    private var busy: Bool { viewModel.killSwitchBusy }
    private var error: String? { viewModel.killSwitchError }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: state?.enabled == true ? "octagon.fill" : "shield.lefthalf.filled")
                    .foregroundColor(state?.enabled == true ? .red : .cyan)
                Text("Tenant Sessions")
                    .font(.subheadline.weight(.semibold))
                    .foregroundColor(.white)
                if state?.enabled == true {
                    Text("BLOCKED")
                        .font(.caption2.weight(.bold))
                        .foregroundColor(.white)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.red)
                        .clipShape(Capsule())
                }
                Spacer()
                Button {
                    Task { await viewModel.refreshKillSwitch() }
                } label: {
                    if busy {
                        ProgressView()
                            .progressViewStyle(CircularProgressViewStyle(tint: .cyan))
                            .scaleEffect(0.75)
                    } else {
                        Text("Check status")
                            .font(.caption.weight(.semibold))
                            .foregroundColor(.cyan)
                    }
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .accessibilityIdentifier("killSwitch.refresh")
            }

            if let error {
                Text(error)
                    .font(.caption)
                    .foregroundColor(.red)
                    .accessibilityIdentifier("killSwitch.error")
            } else if let state {
                Text(state.statusSummary)
                    .font(.caption)
                    .foregroundColor(.white.opacity(0.8))
                    .accessibilityIdentifier("killSwitch.status")
            } else {
                Text("Checking status…")
                    .font(.caption)
                    .foregroundColor(.white.opacity(0.6))
            }

            Button {
                showingConfirmation = true
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: state?.enabled == true ? "play.fill" : "octagon.fill")
                    Text(state?.enabled == true ? "Allow new sessions" : "Stop all sessions")
                        .font(.subheadline.weight(.semibold))
                }
                .foregroundColor(.white)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 10)
                .background(state?.enabled == true ? Color.green : Color.red)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            .buttonStyle(.plain)
            .disabled(busy || state == nil)
            .opacity(busy || state == nil ? 0.55 : 1)
            .accessibilityIdentifier("killSwitch.toggle")
        }
        .padding(14)
        .background(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .fill(state?.enabled == true ? Color.red.opacity(0.18) : Color.white.opacity(0.08))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .stroke(
                    (state?.enabled == true || error != nil) ? Color.red.opacity(0.6) : Color.white.opacity(0.16),
                    lineWidth: 1
                )
        )
        .alert(
            state?.enabled == true ? "Allow New Sessions?" : "Stop All Sessions?",
            isPresented: $showingConfirmation
        ) {
            Button("Cancel", role: .cancel) {}
            if let state {
                Button(
                    state.enabled ? "Allow New Sessions" : "Stop All Sessions",
                    role: state.enabled ? nil : .destructive
                ) {
                    Task { await viewModel.setKillSwitch(enabled: !state.enabled) }
                }
            }
        } message: {
            if let state {
                Text(
                    state.enabled
                        ? "Allow new sessions for tenant \(state.tenantId)? Queued work may start. Stopped sessions will stay stopped."
                        : "Stop all sessions for tenant \(state.tenantId) across every workspace? Workers running matching sessions will exit. New sessions will be blocked."
                )
            }
        }
        .task {
            if viewModel.killSwitchState == nil && !viewModel.killSwitchBusy {
                await viewModel.refreshKillSwitch()
            }
        }
    }
}
