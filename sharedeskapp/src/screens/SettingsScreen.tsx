import { Ionicons } from '@expo/vector-icons';
import * as Clipboard from 'expo-clipboard';
import React, { useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  ScrollView,
  StyleSheet,
  Switch,
  Text,
  TextInput,
  View,
} from 'react-native';
import { ShareDeskApiClient } from '../api/client';
import { useShareDesk } from '../context/ShareDeskContext';
import { formatDeviceId } from '../crypto/identity';
import { DEFAULT_SERVER_URL } from '../protocol/types';
import { COLORS } from '../theme/colors';

export const SettingsScreen: React.FC = () => {
  const { identity, settings, updateSettings } = useShareDesk();
  const [serverDraft, setServerDraft] = useState(settings.serverUrl);
  const [healthChecking, setHealthChecking] = useState(false);
  const [healthStatus, setHealthStatus] = useState<string | null>(null);
  const [copiedPub, setCopiedPub] = useState(false);

  const handleSaveServer = async () => {
    const clean = serverDraft.trim() || DEFAULT_SERVER_URL;
    setServerDraft(clean);
    await updateSettings({ serverUrl: clean });
    setHealthStatus('Servidor guardado y reconectando WebSocket...');
  };

  const handleTestHealth = async () => {
    setHealthChecking(true);
    setHealthStatus(null);
    const t0 = Date.now();
    try {
      const probe = new ShareDeskApiClient(serverDraft.trim() || DEFAULT_SERVER_URL);
      const res = await probe.checkHealth();
      const ms = Date.now() - t0;
      setHealthStatus(`OK (${res.service}) · ${ms} ms`);
    } catch (err) {
      setHealthStatus(
        `Error: ${err instanceof Error ? err.message : 'No disponible'}`,
      );
    } finally {
      setHealthChecking(false);
    }
  };

  const adjustSensitivity = (delta: number) => {
    const next = Math.max(
      0.6,
      Math.min(4.0, Math.round((settings.trackpadSensitivity + delta) * 10) / 10),
    );
    void updateSettings({ trackpadSensitivity: next });
  };

  const handleCopyPublicKey = async () => {
    if (!identity) return;
    await Clipboard.setStringAsync(identity.publicKeyB64);
    setCopiedPub(true);
    setTimeout(() => setCopiedPub(false), 1800);
  };

  return (
    <ScrollView style={styles.container} contentContainerStyle={styles.content}>
      <Text style={styles.pageTitle}>Ajustes</Text>

      {/* Server Card */}
      <View style={styles.card}>
        <Text style={styles.cardTitle}>Servidor ShareDesk</Text>
        <Text style={styles.cardDesc}>
          Por defecto conecta a {DEFAULT_SERVER_URL} (REST + WebSocket /ws).
        </Text>
        <TextInput
          style={styles.input}
          value={serverDraft}
          onChangeText={setServerDraft}
          placeholder={DEFAULT_SERVER_URL}
          placeholderTextColor={COLORS.textMuted}
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
        />
        <View style={styles.btnRow}>
          <Pressable
            onPress={() => void handleSaveServer()}
            style={styles.primaryBtn}
          >
            <Text style={styles.primaryBtnText}>Guardar</Text>
          </Pressable>
          <Pressable
            onPress={() => void handleTestHealth()}
            disabled={healthChecking}
            style={styles.secondaryBtn}
          >
            {healthChecking ? (
              <ActivityIndicator size="small" color={COLORS.primary} />
            ) : (
              <Text style={styles.secondaryBtnText}>Probar /health</Text>
            )}
          </Pressable>
          <Pressable
            onPress={() => {
              setServerDraft(DEFAULT_SERVER_URL);
              void updateSettings({ serverUrl: DEFAULT_SERVER_URL });
              setHealthStatus('Restablecido a servidor por defecto.');
            }}
            style={styles.secondaryBtn}
          >
            <Text style={styles.secondaryBtnText}>Default</Text>
          </Pressable>
        </View>
        {healthStatus && <Text style={styles.healthText}>{healthStatus}</Text>}
      </View>

      {/* Input & Viewer Preferences */}
      <View style={styles.card}>
        <Text style={styles.cardTitle}>Control y Visor</Text>

        <Text style={styles.label}>Modo de puntero por defecto</Text>
        <View style={styles.segmentRow}>
          <Pressable
            onPress={() => void updateSettings({ defaultInputMode: 'touch' })}
            style={[
              styles.segmentBtn,
              settings.defaultInputMode === 'touch' && styles.segmentBtnActive,
            ]}
          >
            <Text
              style={[
                styles.segmentText,
                settings.defaultInputMode === 'touch' &&
                  styles.segmentTextActive,
              ]}
            >
              Toque directo
            </Text>
          </Pressable>
          <Pressable
            onPress={() => void updateSettings({ defaultInputMode: 'trackpad' })}
            style={[
              styles.segmentBtn,
              settings.defaultInputMode === 'trackpad' &&
                styles.segmentBtnActive,
            ]}
          >
            <Text
              style={[
                styles.segmentText,
                settings.defaultInputMode === 'trackpad' &&
                  styles.segmentTextActive,
              ]}
            >
              Trackpad
            </Text>
          </Pressable>
        </View>

        <View style={styles.rowBetween}>
          <Text style={styles.label}>Sensibilidad trackpad</Text>
          <View style={styles.stepper}>
            <Pressable
              onPress={() => adjustSensitivity(-0.2)}
              style={styles.stepBtn}
            >
              <Ionicons name="remove" size={16} color={COLORS.text} />
            </Pressable>
            <Text style={styles.stepVal}>
              {settings.trackpadSensitivity.toFixed(1)}x
            </Text>
            <Pressable
              onPress={() => adjustSensitivity(0.2)}
              style={styles.stepBtn}
            >
              <Ionicons name="add" size={16} color={COLORS.text} />
            </Pressable>
          </View>
        </View>

        <View style={styles.rowBetween}>
          <Text style={styles.label}>Mostrar HUD de FPS / RTT al iniciar</Text>
          <Switch
            value={settings.showHudByDefault}
            onValueChange={(v) => void updateSettings({ showHudByDefault: v })}
            trackColor={{ false: COLORS.border, true: COLORS.primaryStrong }}
            thumbColor={COLORS.white}
          />
        </View>
      </View>

      {/* Cryptographic Identity Card */}
      <View style={styles.card}>
        <Text style={styles.cardTitle}>Identidad criptográfica (SecureStore)</Text>
        <Text style={styles.cardDesc}>
          Par de claves Ed25519 almacenado en el llavero seguro del dispositivo.
        </Text>
        <View style={styles.kvRow}>
          <Text style={styles.kvKey}>Device ID</Text>
          <Text style={styles.kvVal}>
            {identity ? formatDeviceId(identity.deviceId) : '-'}
          </Text>
        </View>
        <View style={styles.kvRow}>
          <Text style={styles.kvKey}>Clave pública (Base64)</Text>
          <Pressable onPress={() => void handleCopyPublicKey()}>
            <Text style={styles.copyLink}>
              {copiedPub ? 'Copiada' : 'Copiar'}
            </Text>
          </Pressable>
        </View>
        <Text style={styles.monoBox} selectable>
          {identity?.publicKeyB64 ?? 'Generando...'}
        </Text>
      </View>

      <Text style={styles.versionFooter}>
        ShareDesk Mobile v1.1.0 · WebRTC P2P + TURN TCP/UDP 4G
      </Text>
    </ScrollView>
  );
};

const styles = StyleSheet.create({
  container: { flex: 1, backgroundColor: COLORS.bg },
  content: { padding: 16, paddingBottom: 32, gap: 14 },
  pageTitle: { color: COLORS.text, fontSize: 22, fontWeight: '800' },
  card: {
    backgroundColor: COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 16,
    gap: 10,
  },
  cardTitle: { color: COLORS.text, fontSize: 16, fontWeight: '700' },
  cardDesc: { color: COLORS.textSecondary, fontSize: 13, lineHeight: 18 },
  input: {
    backgroundColor: COLORS.bg,
    borderWidth: 1,
    borderColor: COLORS.border,
    borderRadius: 12,
    paddingHorizontal: 14,
    paddingVertical: 11,
    color: COLORS.text,
    fontSize: 14,
  },
  btnRow: { flexDirection: 'row', gap: 8 },
  primaryBtn: {
    backgroundColor: COLORS.primary,
    borderRadius: 10,
    paddingHorizontal: 16,
    paddingVertical: 10,
  },
  primaryBtnText: { color: COLORS.bg, fontWeight: '800', fontSize: 13 },
  secondaryBtn: {
    backgroundColor: COLORS.surfaceElevated,
    borderRadius: 10,
    borderWidth: 1,
    borderColor: COLORS.border,
    paddingHorizontal: 12,
    paddingVertical: 10,
    justifyContent: 'center',
  },
  secondaryBtnText: { color: COLORS.text, fontWeight: '600', fontSize: 13 },
  healthText: { color: COLORS.primary, fontSize: 13, fontWeight: '500' },
  label: { color: COLORS.text, fontSize: 14, fontWeight: '500' },
  segmentRow: {
    flexDirection: 'row',
    backgroundColor: COLORS.bg,
    borderRadius: 10,
    padding: 4,
  },
  segmentBtn: {
    flex: 1,
    paddingVertical: 8,
    borderRadius: 8,
    alignItems: 'center',
  },
  segmentBtnActive: { backgroundColor: COLORS.primaryMuted },
  segmentText: { color: COLORS.textSecondary, fontWeight: '600', fontSize: 13 },
  segmentTextActive: { color: COLORS.primary },
  rowBetween: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    paddingTop: 6,
  },
  stepper: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 10,
    backgroundColor: COLORS.bg,
    borderRadius: 10,
    paddingHorizontal: 8,
    paddingVertical: 4,
    borderWidth: 1,
    borderColor: COLORS.border,
  },
  stepBtn: { padding: 4 },
  stepVal: {
    color: COLORS.text,
    fontWeight: '700',
    minWidth: 36,
    textAlign: 'center',
    fontVariant: ['tabular-nums'],
  },
  kvRow: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    alignItems: 'center',
  },
  kvKey: { color: COLORS.textSecondary, fontSize: 13 },
  kvVal: {
    color: COLORS.text,
    fontSize: 14,
    fontWeight: '700',
    fontVariant: ['tabular-nums'],
  },
  copyLink: { color: COLORS.primary, fontSize: 13, fontWeight: '700' },
  monoBox: {
    backgroundColor: COLORS.bg,
    borderRadius: 10,
    padding: 10,
    color: COLORS.textSecondary,
    fontSize: 12,
    fontFamily: 'monospace',
  },
  versionFooter: {
    color: COLORS.textMuted,
    fontSize: 12,
    textAlign: 'center',
    paddingVertical: 8,
  },
});

