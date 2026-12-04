import { Ionicons } from '@expo/vector-icons';
import * as Clipboard from 'expo-clipboard';
import * as Haptics from 'expo-haptics';
import React, { useState } from 'react';
import {
  ActivityIndicator,
  Alert,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Switch,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useShareDesk } from '../context/ShareDeskContext';
import {
  formatDeviceId,
  formatDeviceIdInput,
  parseDeviceId,
} from '../crypto/identity';
import {
  DeviceLookupResponse,
  QUALITY_PRESETS,
  QualityPresetKey,
} from '../protocol/types';
import { COLORS } from '../theme/colors';

const PRESET_KEYS: QualityPresetKey[] = ['balanced', 'hd', 'saver'];

export const ConnectScreen: React.FC = () => {
  const {
    identity,
    settings,
    signaling,
    api,
    recents,
    lastSessionError,
    clearSessionError,
    updateSettings,
    reconnectSignaling,
    connectToRemote,
    deleteRecent,
  } = useShareDesk();

  const [targetIdInput, setTargetIdInput] = useState('');
  const [password, setPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [copiedId, setCopiedId] = useState(false);
  const [lookupLoading, setLookupLoading] = useState(false);
  const [lookupResult, setLookupResult] = useState<DeviceLookupResponse | null>(
    null,
  );
  const [localError, setLocalError] = useState<string | null>(null);

  const handleCopyMyId = async () => {
    if (!identity) return;
    await Clipboard.setStringAsync(formatDeviceId(identity.deviceId));
    void Haptics.selectionAsync();
    setCopiedId(true);
    setTimeout(() => setCopiedId(false), 1800);
  };

  const handleLookupStatus = async () => {
    const parsed = parseDeviceId(targetIdInput);
    if (!parsed) {
      setLocalError('Ingresá un ID válido de 9 dígitos (ej. 482 910 374).');
      return;
    }
    setLocalError(null);
    setLookupLoading(true);
    try {
      const status = await api.getDeviceStatus(parsed);
      setLookupResult(status);
    } catch (err) {
      setLocalError(
        err instanceof Error ? err.message : 'No se pudo consultar el estado.',
      );
      setLookupResult(null);
    } finally {
      setLookupLoading(false);
    }
  };

  const handleConnect = async () => {
    clearSessionError();
    setLocalError(null);
    const parsedId = parseDeviceId(targetIdInput);
    if (!parsedId) {
      setLocalError('Ingresá un ID de equipo válido de 9 dígitos.');
      return;
    }
    if (!password.trim()) {
      setLocalError('Ingresá la contraseña de acceso del equipo remoto.');
      return;
    }

    setConnecting(true);
    try {
      const quality = {
        ...QUALITY_PRESETS[settings.qualityPreset].quality,
        enable_audio: settings.enableAudio,
      };
      await connectToRemote({
        targetId: parsedId,
        password: password.trim(),
        alias: lookupResult?.device_id === parsedId
          ? lookupResult.hostname ?? undefined
          : undefined,
        quality,
      });
    } catch (err) {
      const message =
        err instanceof Error ? err.message : 'No se pudo iniciar la sesión.';
      setLocalError(message);
    } finally {
      setConnecting(false);
    }
  };

  const statusColor =
    signaling.state === 'online'
      ? COLORS.success
      : signaling.state === 'connecting' || signaling.state === 'authenticating'
        ? COLORS.warning
        : COLORS.danger;

  const statusLabel =
    signaling.state === 'online'
      ? 'Conectado'
      : signaling.state === 'connecting'
        ? 'Conectando...'
        : signaling.state === 'authenticating'
          ? 'Autenticando Ed25519...'
          : 'Desconectado';

  const displayError = localError || lastSessionError;

  return (
    <KeyboardAvoidingView
      style={styles.flex}
      behavior={Platform.OS === 'ios' ? 'padding' : undefined}
    >
      <ScrollView
        style={styles.container}
        contentContainerStyle={styles.content}
        keyboardShouldPersistTaps="handled"
      >
        {/* Header & Signaling Pill */}
        <View style={styles.headerRow}>
          <View>
            <Text style={styles.brandTitle}>ShareDesk</Text>
            <Text style={styles.brandSub}>Escritorio remoto WebRTC</Text>
          </View>
          <Pressable
            onPress={reconnectSignaling}
            style={({ pressed }) => [
              styles.statusPill,
              pressed && styles.pressed,
            ]}
          >
            <View style={[styles.statusDot, { backgroundColor: statusColor }]} />
            <Text style={styles.statusText}>{statusLabel}</Text>
          </Pressable>
        </View>

        {/* My Device Identity Card */}
        <View style={styles.card}>
          <View style={styles.cardHeaderRow}>
            <Text style={styles.cardLabel}>ID DE ESTE DISPOSITIVO (ED25519)</Text>
            <Ionicons name="shield-checkmark" size={16} color={COLORS.primary} />
          </View>
          <View style={styles.myIdRow}>
            <Text style={styles.myIdValue}>
              {identity ? formatDeviceId(identity.deviceId) : '--- --- ---'}
            </Text>
            <Pressable
              onPress={() => void handleCopyMyId()}
              style={({ pressed }) => [
                styles.copyBtn,
                pressed && styles.pressed,
              ]}
            >
              <Ionicons
                name={copiedId ? 'checkmark' : 'copy-outline'}
                size={16}
                color={copiedId ? COLORS.success : COLORS.primary}
              />
              <Text
                style={[
                  styles.copyBtnText,
                  copiedId && { color: COLORS.success },
                ]}
              >
                {copiedId ? 'Copiado' : 'Copiar'}
              </Text>
            </Pressable>
          </View>
          <Text style={styles.serverCaption} numberOfLines={1}>
            Servidor: {settings.serverUrl}
          </Text>
        </View>

        {/* Quick Connect Card */}
        <View style={styles.card}>
          <Text style={styles.sectionTitle}>Conectar a un equipo</Text>

          <Text style={styles.inputLabel}>ID remoto (9 dígitos)</Text>
          <View style={styles.inputRow}>
            <TextInput
              style={[styles.input, styles.idInput]}
              value={targetIdInput}
              onChangeText={(txt) => {
                setTargetIdInput(formatDeviceIdInput(txt));
                setLookupResult(null);
              }}
              placeholder="883 000 000"
              placeholderTextColor={COLORS.textMuted}
              keyboardType="number-pad"
              maxLength={11}
              returnKeyType="next"
            />
            <Pressable
              onPress={() => void handleLookupStatus()}
              disabled={lookupLoading}
              style={({ pressed }) => [
                styles.lookupBtn,
                pressed && styles.pressed,
              ]}
            >
              {lookupLoading ? (
                <ActivityIndicator size="small" color={COLORS.primary} />
              ) : (
                <Ionicons name="search" size={18} color={COLORS.primary} />
              )}
            </Pressable>
          </View>

          {lookupResult && (
            <View
              style={[
                styles.lookupBanner,
                {
                  backgroundColor: lookupResult.online
                    ? COLORS.successMuted
                    : COLORS.surfaceElevated,
                },
              ]}
            >
              <View
                style={[
                  styles.statusDot,
                  {
                    backgroundColor: lookupResult.online
                      ? COLORS.success
                      : COLORS.textMuted,
                  },
                ]}
              />
              <Text style={styles.lookupText}>
                {lookupResult.online
                  ? `En línea · ${lookupResult.hostname ?? 'Host'} (${lookupResult.os ?? 'Other'})`
                  : 'Equipo desconectado en este momento'}
              </Text>
            </View>
          )}

          <Text style={[styles.inputLabel, { marginTop: 14 }]}>
            Contraseña de acceso
          </Text>
          <View style={styles.inputRow}>
            <TextInput
              style={[styles.input, { flex: 1 }]}
              value={password}
              onChangeText={setPassword}
              placeholder="Ej. DEMO12 o clave fija"
              placeholderTextColor={COLORS.textMuted}
              secureTextEntry={!showPassword}
              autoCapitalize="none"
              autoCorrect={false}
              returnKeyType="go"
              onSubmitEditing={() => void handleConnect()}
            />
            <Pressable
              onPress={() => setShowPassword((v) => !v)}
              style={styles.eyeBtn}
            >
              <Ionicons
                name={showPassword ? 'eye-off-outline' : 'eye-outline'}
                size={20}
                color={COLORS.textSecondary}
              />
            </Pressable>
          </View>

          {/* Stream Quality Presets */}
          <Text style={[styles.inputLabel, { marginTop: 16 }]}>
            Calidad de video (H.264 HW)
          </Text>
          <View style={styles.presetRow}>
            {PRESET_KEYS.map((key) => {
              const active = settings.qualityPreset === key;
              return (
                <Pressable
                  key={key}
                  onPress={() => void updateSettings({ qualityPreset: key })}
                  style={[styles.presetChip, active && styles.presetChipActive]}
                >
                  <Text
                    style={[
                      styles.presetChipText,
                      active && styles.presetChipTextActive,
                    ]}
                  >
                    {key === 'balanced'
                      ? '720p60'
                      : key === 'hd'
                        ? '1080p60'
                        : '720p30'}
                  </Text>
                </Pressable>
              );
            })}
          </View>
          <Text style={styles.presetHint}>
            {QUALITY_PRESETS[settings.qualityPreset].description}
          </Text>

          <View style={styles.switchRow}>
            <View style={styles.switchLabelWrap}>
              <Ionicons
                name="volume-high-outline"
                size={18}
                color={COLORS.textSecondary}
              />
              <Text style={styles.switchLabel}>Audio remoto (Opus 48 kHz)</Text>
            </View>
            <Switch
              value={settings.enableAudio}
              onValueChange={(v) => void updateSettings({ enableAudio: v })}
              trackColor={{ false: COLORS.border, true: COLORS.primaryStrong }}
              thumbColor={COLORS.white}
            />
          </View>

          {displayError && (
            <View style={styles.errorBox}>
              <Ionicons name="alert-circle" size={18} color={COLORS.danger} />
              <Text style={styles.errorText}>{displayError}</Text>
            </View>
          )}

          <Pressable
            onPress={() => void handleConnect()}
            disabled={connecting || signaling.state !== 'online'}
            style={({ pressed }) => [
              styles.connectBtn,
              (connecting || signaling.state !== 'online') &&
                styles.connectBtnDisabled,
              pressed && styles.pressed,
            ]}
          >
            {connecting ? (
              <ActivityIndicator color={COLORS.bg} />
            ) : (
              <>
                <Ionicons name="desktop-outline" size={20} color={COLORS.bg} />
                <Text style={styles.connectBtnText}>Conectar</Text>
              </>
            )}
          </Pressable>
        </View>

        {/* Recent Connections */}
        {recents.length > 0 && (
          <View style={styles.card}>
            <Text style={styles.sectionTitle}>Recientes</Text>
            {recents.map((item) => (
              <Pressable
                key={item.device_id}
                onPress={() => {
                  setTargetIdInput(formatDeviceId(item.device_id));
                  setLookupResult(null);
                  void Haptics.selectionAsync();
                }}
                onLongPress={() => {
                  Alert.alert(
                    'Quitar reciente',
                    `¿Quitar ${item.alias} (${formatDeviceId(item.device_id)}) del historial?`,
                    [
                      { text: 'Cancelar', style: 'cancel' },
                      {
                        text: 'Quitar',
                        style: 'destructive',
                        onPress: () => void deleteRecent(item.device_id),
                      },
                    ],
                  );
                }}
                style={({ pressed }) => [
                  styles.recentRow,
                  pressed && styles.pressed,
                ]}
              >
                <View style={styles.recentIcon}>
                  <Ionicons
                    name="laptop-outline"
                    size={18}
                    color={COLORS.primary}
                  />
                </View>
                <View style={styles.recentInfo}>
                  <Text style={styles.recentAlias} numberOfLines={1}>
                    {item.alias}
                  </Text>
                  <Text style={styles.recentId}>
                    {formatDeviceId(item.device_id)}
                  </Text>
                </View>
                <Ionicons
                  name="arrow-forward-circle-outline"
                  size={20}
                  color={COLORS.textSecondary}
                />
              </Pressable>
            ))}
          </View>
        )}
      </ScrollView>
    </KeyboardAvoidingView>
  );
};

const styles = StyleSheet.create({
  flex: { flex: 1 },
  container: { flex: 1, backgroundColor: COLORS.bg },
  content: { padding: 16, paddingBottom: 32, gap: 14 },
  headerRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    marginBottom: 4,
  },
  brandTitle: {
    color: COLORS.text,
    fontSize: 24,
    fontWeight: '800',
    letterSpacing: -0.4,
  },
  brandSub: { color: COLORS.textSecondary, fontSize: 13, marginTop: 2 },
  statusPill: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 7,
    backgroundColor: COLORS.surface,
    borderWidth: 1,
    borderColor: COLORS.border,
    paddingHorizontal: 12,
    paddingVertical: 7,
    borderRadius: 999,
  },
  statusDot: { width: 8, height: 8, borderRadius: 4 },
  statusText: { color: COLORS.text, fontSize: 12, fontWeight: '600' },
  card: {
    backgroundColor: COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 16,
  },
  cardHeaderRow: {
    flexDirection: 'row',
    justifyContent: 'space-between',
    alignItems: 'center',
  },
  cardLabel: {
    color: COLORS.textSecondary,
    fontSize: 11,
    fontWeight: '700',
    letterSpacing: 0.8,
  },
  myIdRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    marginTop: 8,
  },
  myIdValue: {
    color: COLORS.text,
    fontSize: 26,
    fontWeight: '800',
    letterSpacing: 1.5,
    fontVariant: ['tabular-nums'],
  },
  copyBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
    backgroundColor: COLORS.primaryMuted,
    paddingHorizontal: 12,
    paddingVertical: 8,
    borderRadius: 10,
  },
  copyBtnText: { color: COLORS.primary, fontSize: 13, fontWeight: '700' },
  serverCaption: { color: COLORS.textMuted, fontSize: 12, marginTop: 8 },
  sectionTitle: {
    color: COLORS.text,
    fontSize: 17,
    fontWeight: '700',
    marginBottom: 12,
  },
  inputLabel: {
    color: COLORS.textSecondary,
    fontSize: 13,
    fontWeight: '600',
    marginBottom: 6,
  },
  inputRow: { flexDirection: 'row', alignItems: 'center', gap: 8 },
  input: {
    backgroundColor: COLORS.bg,
    borderWidth: 1,
    borderColor: COLORS.border,
    borderRadius: 12,
    paddingHorizontal: 14,
    paddingVertical: 12,
    color: COLORS.text,
    fontSize: 16,
  },
  idInput: {
    flex: 1,
    fontSize: 20,
    fontWeight: '700',
    letterSpacing: 1.4,
    fontVariant: ['tabular-nums'],
  },
  lookupBtn: {
    width: 48,
    height: 48,
    borderRadius: 12,
    backgroundColor: COLORS.primaryMuted,
    borderWidth: 1,
    borderColor: COLORS.border,
    alignItems: 'center',
    justifyContent: 'center',
  },
  eyeBtn: {
    position: 'absolute',
    right: 12,
    padding: 6,
  },
  lookupBanner: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    marginTop: 8,
    paddingHorizontal: 12,
    paddingVertical: 8,
    borderRadius: 10,
  },
  lookupText: { color: COLORS.text, fontSize: 13, fontWeight: '500' },
  presetRow: { flexDirection: 'row', gap: 8 },
  presetChip: {
    flex: 1,
    paddingVertical: 9,
    borderRadius: 10,
    backgroundColor: COLORS.bg,
    borderWidth: 1,
    borderColor: COLORS.border,
    alignItems: 'center',
  },
  presetChipActive: {
    backgroundColor: COLORS.primaryMuted,
    borderColor: COLORS.primary,
  },
  presetChipText: {
    color: COLORS.textSecondary,
    fontSize: 13,
    fontWeight: '700',
  },
  presetChipTextActive: { color: COLORS.primary },
  presetHint: { color: COLORS.textMuted, fontSize: 12, marginTop: 6 },
  switchRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    marginTop: 14,
    paddingTop: 12,
    borderTopWidth: 1,
    borderTopColor: COLORS.borderSubtle,
  },
  switchLabelWrap: { flexDirection: 'row', alignItems: 'center', gap: 8 },
  switchLabel: { color: COLORS.text, fontSize: 14, fontWeight: '500' },
  errorBox: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
    backgroundColor: COLORS.dangerMuted,
    borderRadius: 10,
    padding: 10,
    marginTop: 12,
  },
  errorText: { color: '#FCA5A5', fontSize: 13, flex: 1 },
  connectBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'center',
    gap: 8,
    backgroundColor: COLORS.primary,
    borderRadius: 12,
    paddingVertical: 14,
    marginTop: 16,
  },
  connectBtnDisabled: { opacity: 0.45 },
  connectBtnText: { color: COLORS.bg, fontSize: 16, fontWeight: '800' },
  recentRow: {
    flexDirection: 'row',
    alignItems: 'center',
    paddingVertical: 10,
    borderTopWidth: 1,
    borderTopColor: COLORS.borderSubtle,
    gap: 12,
  },
  recentIcon: {
    width: 36,
    height: 36,
    borderRadius: 10,
    backgroundColor: COLORS.primaryMuted,
    alignItems: 'center',
    justifyContent: 'center',
  },
  recentInfo: { flex: 1 },
  recentAlias: { color: COLORS.text, fontSize: 15, fontWeight: '600' },
  recentId: {
    color: COLORS.textSecondary,
    fontSize: 13,
    fontVariant: ['tabular-nums'],
  },
  pressed: { opacity: 0.72 },
});

