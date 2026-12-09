import { Ionicons } from '@expo/vector-icons';
import * as Clipboard from 'expo-clipboard';
import * as Haptics from 'expo-haptics';
import { useKeepAwake } from 'expo-keep-awake';
import * as ScreenOrientation from 'expo-screen-orientation';
import { StatusBar } from 'expo-status-bar';
import React, { useEffect, useState } from 'react';
import {
  ActivityIndicator,
  BackHandler,
  Modal,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
  useWindowDimensions,
} from 'react-native';
import { RTCView } from 'react-native-webrtc';
import { KeyboardOverlay } from '../components/KeyboardOverlay';
import { ViewerTouchSurface } from '../components/ViewerTouchSurface';
import { useShareDesk } from '../context/ShareDeskContext';
import { formatDeviceId } from '../crypto/identity';
import { InputMode } from '../protocol/types';
import { COLORS } from '../theme/colors';

export const ViewerScreen: React.FC = () => {
  useKeepAwake();

  const {
    activeSession,
    viewerRef,
    settings,
    disconnectRemote,
    toggleAudioMute,
  } = useShareDesk();

  const { width: winWidth, height: winHeight } = useWindowDimensions();
  const [inputMode, setInputMode] = useState<InputMode>(
    settings.defaultInputMode,
  );
  const [decodedDims, setDecodedDims] = useState<{
    width: number;
    height: number;
  } | null>(null);
  const [showHud, setShowHud] = useState<boolean>(settings.showHudByDefault);
  const [toolbarCollapsed, setToolbarCollapsed] = useState(false);
  const [keyboardVisible, setKeyboardVisible] = useState(false);
  const [monitorModalOpen, setMonitorModalOpen] = useState(false);
  const [clipboardModalOpen, setClipboardModalOpen] = useState(false);
  const [clipboardDraft, setClipboardDraft] = useState('');
  const [toast, setToast] = useState<string | null>(null);

  const showToast = (msg: string) => {
    setToast(msg);
    setTimeout(() => {
      setToast((curr) => (curr === msg ? null : curr));
    }, 2200);
  };

  // Force full-screen landscape orientation while in the remote viewer
  useEffect(() => {
    void ScreenOrientation.lockAsync(
      ScreenOrientation.OrientationLock.LANDSCAPE,
    ).catch(() => {});

    return () => {
      void ScreenOrientation.lockAsync(
        ScreenOrientation.OrientationLock.DEFAULT,
      ).catch(() => {});
    };
  }, []);

  // Android hardware back button handling
  useEffect(() => {
    const sub = BackHandler.addEventListener('hardwareBackPress', () => {
      if (keyboardVisible) {
        setKeyboardVisible(false);
        return true;
      }
      if (monitorModalOpen) {
        setMonitorModalOpen(false);
        return true;
      }
      if (clipboardModalOpen) {
        setClipboardModalOpen(false);
        return true;
      }
      disconnectRemote('viewer back button');
      return true;
    });
    return () => sub.remove();
  }, [keyboardVisible, monitorModalOpen, clipboardModalOpen, disconnectRemote]);

  // Notify when Host sends clipboard text
  useEffect(() => {
    if (activeSession?.lastRemoteClipboard) {
      showToast('Portapapeles recibido del equipo remoto');
    }
  }, [activeSession?.lastRemoteClipboard]);

  if (!activeSession) return null;

  const { stats, displays, activeDisplay, streamUrl, audioMuted } = activeSession;
  const tele = stats.hostTelemetry;
  const videoWidth = decodedDims?.width ?? tele?.width ?? 1280;
  const videoHeight = decodedDims?.height ?? tele?.height ?? 720;
  const displayFps =
    stats.decodeFps > 0
      ? Math.round(stats.decodeFps)
      : stats.framesDecoded > 0 && tele
        ? Math.round(tele.capture_fps)
        : 0;
  const displayRtt = stats.rttMs > 0 ? stats.rttMs.toFixed(1) : '--';
  const displayKbps =
    stats.rxKbps > 0
      ? Math.round(stats.rxKbps)
      : tele?.bitrate_kbps ?? 0;

  const handleToggleInputMode = () => {
    const next: InputMode = inputMode === 'touch' ? 'trackpad' : 'touch';
    setInputMode(next);
    void Haptics.selectionAsync();
    showToast(next === 'touch' ? 'Modo Toque directo' : 'Modo Trackpad');
  };

  const handleSendPhoneClipboard = async () => {
    const text = await Clipboard.getStringAsync();
    if (!text) {
      showToast('El portapapeles del teléfono está vacío');
      return;
    }
    viewerRef.current?.sendClipboardText(text);
    void Haptics.selectionAsync();
    showToast('Portapapeles enviado al Host');
    setClipboardModalOpen(false);
  };

  const handleSendCustomClipboard = () => {
    if (!clipboardDraft) return;
    viewerRef.current?.sendClipboardText(clipboardDraft);
    setClipboardDraft('');
    setClipboardModalOpen(false);
    showToast('Texto enviado al portapapeles del Host');
  };

  const handleSelectMonitor = (index: number) => {
    viewerRef.current?.sendSelectDisplay(index);
    setMonitorModalOpen(false);
    showToast(`Cambiando a Monitor ${index + 1}`);
  };

  const handleTriggerRemoteUnlock = () => {
    viewerRef.current?.sendWakeLockScreen();
    setKeyboardVisible(true);
    void Haptics.selectionAsync();
    showToast('Escribí la contraseña/PIN del equipo y presioná Enter');
  };

  const showNegotiationOverlay = activeSession.phase !== 'connected';
  const hostIsLocked = Boolean(tele?.host_locked);

  return (
    <View style={styles.root}>
      <StatusBar hidden />

      {/* Remote WebRTC H.264 Video View (zOrder=1 media-overlay avoids Android opaque-root black occlusion while staying beneath RN HUD/modals) */}
      {streamUrl && (
        <RTCView
          key={streamUrl}
          streamURL={streamUrl}
          objectFit="contain"
          style={StyleSheet.absoluteFill}
          zOrder={1}
          onDimensionsChange={(ev: any) => {
            const w = ev?.nativeEvent?.width;
            const h = ev?.nativeEvent?.height;
            if (typeof w === 'number' && typeof h === 'number' && w > 0 && h > 0) {
              setDecodedDims({ width: w, height: h });
            }
          }}
        />
      )}

      {showNegotiationOverlay && (
        <View style={styles.loadingOverlay}>
          <ActivityIndicator size="large" color={COLORS.primary} />
          <Text style={styles.loadingTitle}>
            {activeSession.phase === 'requesting'
              ? `Solicitando acceso a ${activeSession.targetLabel}...`
              : activeSession.phase === 'retrying_relay'
                ? 'Conectando vía servidor TURN Relay (4G / Red Externa)...'
                : 'Estableciendo transporte WebRTC (ICE / H.264)...'}
          </Text>
          <Text style={styles.loadingSub}>
            ID {formatDeviceId(activeSession.targetId)} · ICE: {stats.iceState} · Peer:{' '}
            {stats.connectionState}
            {stats.transportMode === 'relay' ? ' · TURN Relay' : ''}
          </Text>
          <Pressable
            onPress={() => disconnectRemote('cancelled by user')}
            style={styles.cancelBtn}
          >
            <Text style={styles.cancelBtnText}>Cancelar</Text>
          </Pressable>
        </View>
      )}

      {/* Interactive Touch / Trackpad Input Layer */}
      {streamUrl && !showNegotiationOverlay && (
        <ViewerTouchSurface
          mode={inputMode}
          videoWidth={videoWidth}
          videoHeight={videoHeight}
          sensitivity={settings.trackpadSensitivity}
          onMoveAbs={(x, y) => viewerRef.current?.sendMouseMoveAbs(x, y)}
          onMoveRel={(dx, dy) => viewerRef.current?.sendMouseMoveRel(dx, dy)}
          onMouseButton={(b, p) => viewerRef.current?.sendMouseButton(b, p)}
          onMouseClick={(b) => viewerRef.current?.sendMouseClick(b)}
          onMouseClickAt={(x, y, b) => viewerRef.current?.sendMouseClickAt(x, y, b)}
          onMouseWheel={(dx, dy) => viewerRef.current?.sendMouseWheel(dx, dy)}
        />
      )}

      {/* Top-Left Telemetry HUD (FPS / RTT / Bitrate / Encoder / Monitor) */}
      {showHud && (
        <View style={styles.hudPill} pointerEvents="none">
          <View
            style={[
              styles.hudDot,
              {
                backgroundColor: stats.dataChannelOpen
                  ? COLORS.success
                  : COLORS.warning,
              },
            ]}
          />
          <Text style={styles.hudMetric}>{displayFps} FPS</Text>
          <Text style={styles.hudSep}>·</Text>
          <Text style={styles.hudMetric}>{displayRtt} ms</Text>
          {stats.framesDecoded === 0 && (
            <>
              <Text style={styles.hudSep}>·</Text>
              <Text style={[styles.hudSub, { color: COLORS.warning }]}>
                RX {stats.videoPacketsReceived} pkts
              </Text>
            </>
          )}
          {displayKbps > 0 && (
            <>
              <Text style={styles.hudSep}>·</Text>
              <Text style={styles.hudSub}>
                {(displayKbps / 1000).toFixed(1)} Mbps
              </Text>
            </>
          )}
          {tele && (
            <>
              <Text style={styles.hudSep}>·</Text>
              <Text style={styles.hudSub}>
                {tele.width}×{tele.height}
              </Text>
              {tele.zero_copy_gpu && (
                <View style={styles.gpuBadge}>
                  <Text style={styles.gpuBadgeText}>GPU</Text>
                </View>
              )}
            </>
          )}
        </View>
      )}

      {/* Top-Right Collapsible Floating Toolbar */}
      <View style={styles.toolbarWrap}>
        {!toolbarCollapsed && (
          <View style={styles.toolbar}>
            <Pressable
              onPress={handleToggleInputMode}
              style={[
                styles.toolBtn,
                inputMode === 'trackpad' && styles.toolBtnActive,
              ]}
            >
              <Ionicons
                name={
                  inputMode === 'touch'
                    ? 'finger-print-outline'
                    : 'tablet-landscape-outline'
                }
                size={18}
                color={inputMode === 'trackpad' ? COLORS.primary : COLORS.text}
              />
              <Text style={styles.toolLabel}>
                {inputMode === 'touch' ? 'Toque' : 'Pad'}
              </Text>
            </Pressable>

            <Pressable
              onPress={handleTriggerRemoteUnlock}
              style={[
                styles.toolBtn,
                hostIsLocked && styles.toolBtnActive,
              ]}
            >
              <Ionicons
                name="lock-open-outline"
                size={18}
                color={hostIsLocked ? COLORS.warning : COLORS.text}
              />
            </Pressable>

            <Pressable
              onPress={() => setKeyboardVisible((v) => !v)}
              style={[
                styles.toolBtn,
                keyboardVisible && styles.toolBtnActive,
              ]}
            >
              <Ionicons
                name="keypad-outline"
                size={18}
                color={keyboardVisible ? COLORS.primary : COLORS.text}
              />
            </Pressable>

            <Pressable
              onPress={() => setMonitorModalOpen(true)}
              style={styles.toolBtn}
            >
              <Ionicons name="desktop-outline" size={18} color={COLORS.text} />
              {displays.length > 1 && (
                <Text style={styles.toolLabel}>
                  {activeDisplay + 1}/{displays.length}
                </Text>
              )}
            </Pressable>

            <Pressable
              onPress={() => setClipboardModalOpen(true)}
              style={styles.toolBtn}
            >
              <Ionicons name="clipboard-outline" size={18} color={COLORS.text} />
            </Pressable>

            <Pressable onPress={toggleAudioMute} style={styles.toolBtn}>
              <Ionicons
                name={audioMuted ? 'volume-mute-outline' : 'volume-high-outline'}
                size={18}
                color={audioMuted ? COLORS.textMuted : COLORS.text}
              />
            </Pressable>

            <Pressable
              onPress={() => {
                viewerRef.current?.sendRequestKeyframe();
                showToast('Keyframe H.264 solicitado');
              }}
              style={styles.toolBtn}
            >
              <Ionicons name="refresh-outline" size={18} color={COLORS.text} />
            </Pressable>

            <Pressable
              onPress={() => setShowHud((v) => !v)}
              style={[styles.toolBtn, showHud && styles.toolBtnActive]}
            >
              <Ionicons
                name="speedometer-outline"
                size={18}
                color={showHud ? COLORS.primary : COLORS.text}
              />
            </Pressable>

            <Pressable
              onPress={() => disconnectRemote('viewer disconnected')}
              style={[styles.toolBtn, styles.disconnectBtn]}
            >
              <Ionicons name="close" size={18} color={COLORS.white} />
            </Pressable>
          </View>
        )}

        <Pressable
          onPress={() => setToolbarCollapsed((v) => !v)}
          style={styles.collapseToggle}
        >
          <Ionicons
            name={toolbarCollapsed ? 'chevron-back' : 'chevron-forward'}
            size={18}
            color={COLORS.text}
          />
        </Pressable>
      </View>

      {/* Transient Toast Banner */}
      {toast && (
        <View style={styles.toast} pointerEvents="none">
          <Text style={styles.toastText}>{toast}</Text>
        </View>
      )}

      {/* Virtual Keyboard + Shortcut Bar */}
      <KeyboardOverlay
        visible={keyboardVisible}
        onClose={() => setKeyboardVisible(false)}
        onKey={(code, pressed) => viewerRef.current?.sendKey(code, pressed)}
        onKeyTap={(code) => viewerRef.current?.sendKeyTap(code)}
        onKeyCombo={(codes) => viewerRef.current?.sendKeyCombo(codes)}
        onSendText={(text) => viewerRef.current?.sendText(text)}
      />

      {/* Multi-Monitor Selector Modal */}
      <Modal
        visible={monitorModalOpen}
        transparent
        animationType="fade"
        onRequestClose={() => setMonitorModalOpen(false)}
      >
        <Pressable
          style={styles.modalBackdrop}
          onPress={() => setMonitorModalOpen(false)}
        >
          <Pressable style={styles.modalCard} onPress={() => {}}>
            <View style={styles.modalHeader}>
              <Text style={styles.modalTitle}>Seleccionar Monitor</Text>
              <Pressable onPress={() => setMonitorModalOpen(false)}>
                <Ionicons name="close" size={22} color={COLORS.textSecondary} />
              </Pressable>
            </View>

            {displays.length === 0 ? (
              <Text style={styles.modalEmpty}>
                Esperando lista de monitores del Host...
              </Text>
            ) : (
              <>
                <ScrollView style={{ maxHeight: 220 }}>
                  {displays.map((d) => {
                    const selected = d.index === activeDisplay;
                    return (
                      <Pressable
                        key={d.index}
                        onPress={() => handleSelectMonitor(d.index)}
                        style={[
                          styles.monitorItem,
                          selected && styles.monitorItemSelected,
                        ]}
                      >
                        <Ionicons
                          name="desktop-outline"
                          size={20}
                          color={selected ? COLORS.primary : COLORS.textSecondary}
                        />
                        <View style={{ flex: 1 }}>
                          <Text style={styles.monitorName}>
                            {d.name || `Monitor ${d.index + 1}`}
                            {d.is_primary ? ' (Principal)' : ''}
                          </Text>
                          <Text style={styles.monitorMeta}>
                            {d.width}×{d.height} · pos ({d.x}, {d.y})
                          </Text>
                        </View>
                        {selected && (
                          <Ionicons
                            name="checkmark-circle"
                            size={20}
                            color={COLORS.primary}
                          />
                        )}
                      </Pressable>
                    );
                  })}
                </ScrollView>
                {displays.length === 1 && (
                  <Text style={styles.modalHint}>
                    Si el Host tiene 2 monitores en Linux Wayland, tocá "Re-seleccionar pantallas (Wayland)" en el Host y marcá ambos monitores una sola vez.
                  </Text>
                )}
              </>
            )}
          </Pressable>
        </Pressable>
      </Modal>

      {/* Clipboard Modal */}
      <Modal
        visible={clipboardModalOpen}
        transparent
        animationType="fade"
        onRequestClose={() => setClipboardModalOpen(false)}
      >
        <Pressable
          style={styles.modalBackdrop}
          onPress={() => setClipboardModalOpen(false)}
        >
          <Pressable style={styles.modalCard} onPress={() => {}}>
            <View style={styles.modalHeader}>
              <Text style={styles.modalTitle}>Portapapeles Remoto</Text>
              <Pressable onPress={() => setClipboardModalOpen(false)}>
                <Ionicons name="close" size={22} color={COLORS.textSecondary} />
              </Pressable>
            </View>

            <Pressable
              onPress={() => void handleSendPhoneClipboard()}
              style={styles.clipActionBtn}
            >
              <Ionicons
                name="arrow-up-circle-outline"
                size={20}
                color={COLORS.bg}
              />
              <Text style={styles.clipActionText}>
                Enviar portapapeles de este dispositivo al Host
              </Text>
            </Pressable>

            <TextInput
              style={styles.clipInput}
              value={clipboardDraft}
              onChangeText={setClipboardDraft}
              placeholder="O escribí/pegá texto para enviar..."
              placeholderTextColor={COLORS.textMuted}
              multiline
            />

            <Pressable
              onPress={handleSendCustomClipboard}
              disabled={!clipboardDraft}
              style={[
                styles.clipSendBtn,
                !clipboardDraft && { opacity: 0.45 },
              ]}
            >
              <Text style={styles.clipSendText}>Enviar texto</Text>
            </Pressable>

            {activeSession.lastRemoteClipboard && (
              <View style={styles.remoteClipBox}>
                <Text style={styles.remoteClipLabel}>
                  Último texto recibido del Host (copiado localmente):
                </Text>
                <Text style={styles.remoteClipValue} numberOfLines={3}>
                  {activeSession.lastRemoteClipboard}
                </Text>
              </View>
            )}
          </Pressable>
        </Pressable>
      </Modal>
    </View>
  );
};

const styles = StyleSheet.create({
  root: {
    flex: 1,
    backgroundColor: COLORS.black,
  },
  loadingOverlay: {
    ...StyleSheet.absoluteFillObject,
    backgroundColor: COLORS.bg,
    alignItems: 'center',
    justifyContent: 'center',
    padding: 24,
    gap: 10,
  },
  loadingTitle: {
    color: COLORS.text,
    fontSize: 17,
    fontWeight: '700',
    marginTop: 8,
    textAlign: 'center',
  },
  loadingSub: {
    color: COLORS.textSecondary,
    fontSize: 13,
    textAlign: 'center',
  },
  cancelBtn: {
    marginTop: 14,
    backgroundColor: COLORS.dangerMuted,
    borderWidth: 1,
    borderColor: COLORS.danger,
    paddingHorizontal: 20,
    paddingVertical: 10,
    borderRadius: 10,
  },
  cancelBtnText: { color: '#FCA5A5', fontWeight: '700' },
  hudPill: {
    position: 'absolute',
    top: 12,
    left: 16,
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
    backgroundColor: COLORS.surfaceGlass,
    borderWidth: 1,
    borderColor: COLORS.borderSubtle,
    borderRadius: 999,
    paddingHorizontal: 11,
    paddingVertical: 5,
  },
  hudDot: { width: 7, height: 7, borderRadius: 4 },
  hudMetric: {
    color: COLORS.text,
    fontSize: 12,
    fontWeight: '700',
    fontVariant: ['tabular-nums'],
  },
  hudSub: {
    color: COLORS.textSecondary,
    fontSize: 11,
    fontWeight: '600',
    fontVariant: ['tabular-nums'],
  },
  hudSep: { color: COLORS.textMuted, fontSize: 11 },
  gpuBadge: {
    backgroundColor: COLORS.successMuted,
    paddingHorizontal: 6,
    paddingVertical: 1,
    borderRadius: 4,
  },
  gpuBadgeText: { color: COLORS.success, fontSize: 10, fontWeight: '800' },
  toolbarWrap: {
    position: 'absolute',
    top: 10,
    right: 14,
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
  },
  toolbar: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 4,
    backgroundColor: COLORS.surfaceGlass,
    borderWidth: 1,
    borderColor: COLORS.borderSubtle,
    borderRadius: 12,
    padding: 4,
  },
  toolBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 4,
    paddingHorizontal: 9,
    paddingVertical: 7,
    borderRadius: 8,
  },
  toolBtnActive: {
    backgroundColor: COLORS.primaryMuted,
  },
  toolLabel: { color: COLORS.text, fontSize: 11, fontWeight: '700' },
  disconnectBtn: {
    backgroundColor: COLORS.danger,
  },
  collapseToggle: {
    width: 34,
    height: 34,
    borderRadius: 10,
    backgroundColor: COLORS.surfaceGlass,
    borderWidth: 1,
    borderColor: COLORS.borderSubtle,
    alignItems: 'center',
    justifyContent: 'center',
  },
  toast: {
    position: 'absolute',
    top: 54,
    alignSelf: 'center',
    backgroundColor: COLORS.surfaceGlass,
    borderWidth: 1,
    borderColor: COLORS.primary,
    paddingHorizontal: 14,
    paddingVertical: 7,
    borderRadius: 999,
  },
  toastText: { color: COLORS.text, fontSize: 12, fontWeight: '600' },
  unlockFloatingBtn: {
    position: 'absolute',
    bottom: 20,
    alignSelf: 'center',
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    backgroundColor: COLORS.primary,
    paddingHorizontal: 18,
    paddingVertical: 11,
    borderRadius: 999,
    borderWidth: 1,
    borderColor: COLORS.white,
  },
  unlockFloatingText: {
    color: COLORS.bg,
    fontSize: 13,
    fontWeight: '800',
  },
  modalBackdrop: {
    flex: 1,
    backgroundColor: 'rgba(0,0,0,0.68)',
    alignItems: 'center',
    justifyContent: 'center',
    padding: 20,
  },
  modalCard: {
    width: '100%',
    maxWidth: 460,
    backgroundColor: COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 16,
    gap: 10,
  },
  modalHeader: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
  },
  modalTitle: { color: COLORS.text, fontSize: 16, fontWeight: '800' },
  modalEmpty: { color: COLORS.textSecondary, fontSize: 13, paddingVertical: 12 },
  modalHint: {
    color: COLORS.textMuted,
    fontSize: 12,
    lineHeight: 17,
    marginTop: 2,
  },
  monitorItem: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    padding: 12,
    borderRadius: 12,
    backgroundColor: COLORS.bg,
    borderWidth: 1,
    borderColor: COLORS.border,
    marginBottom: 8,
  },
  monitorItemSelected: {
    borderColor: COLORS.primary,
    backgroundColor: COLORS.primaryMuted,
  },
  monitorName: { color: COLORS.text, fontSize: 14, fontWeight: '700' },
  monitorMeta: { color: COLORS.textSecondary, fontSize: 12, marginTop: 2 },
  clipActionBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 8,
    backgroundColor: COLORS.primary,
    borderRadius: 10,
    paddingVertical: 10,
    paddingHorizontal: 12,
  },
  clipActionText: { color: COLORS.bg, fontSize: 13, fontWeight: '800' },
  clipInput: {
    backgroundColor: COLORS.bg,
    borderWidth: 1,
    borderColor: COLORS.border,
    borderRadius: 10,
    padding: 10,
    color: COLORS.text,
    minHeight: 58,
    textAlignVertical: 'top',
  },
  clipSendBtn: {
    backgroundColor: COLORS.surfaceElevated,
    borderWidth: 1,
    borderColor: COLORS.primary,
    borderRadius: 10,
    paddingVertical: 9,
    alignItems: 'center',
  },
  clipSendText: { color: COLORS.primary, fontWeight: '700', fontSize: 13 },
  remoteClipBox: {
    backgroundColor: COLORS.bg,
    borderRadius: 10,
    padding: 10,
    borderWidth: 1,
    borderColor: COLORS.borderSubtle,
  },
  remoteClipLabel: { color: COLORS.textMuted, fontSize: 11, marginBottom: 4 },
  remoteClipValue: { color: COLORS.textSecondary, fontSize: 12 },
});

