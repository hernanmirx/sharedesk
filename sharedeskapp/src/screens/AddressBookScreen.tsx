import { Ionicons } from '@expo/vector-icons';
import React, { useCallback, useEffect, useState } from 'react';
import {
  ActivityIndicator,
  Alert,
  Modal,
  Pressable,
  RefreshControl,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useShareDesk } from '../context/ShareDeskContext';
import { formatDeviceId } from '../crypto/identity';
import { DeviceRecord, PlatformOs } from '../protocol/types';
import { COLORS } from '../theme/colors';

function osIconName(os: PlatformOs): keyof typeof Ionicons.glyphMap {
  switch (os) {
    case 'Linux':
      return 'terminal-outline';
    case 'Windows':
      return 'grid-outline';
    case 'MacOs':
      return 'laptop-outline';
    default:
      return 'phone-portrait-outline';
  }
}

function formatLastSeen(iso: string | null): string {
  if (!iso) return 'Sin registros';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString();
}

export const AddressBookScreen: React.FC = () => {
  const {
    identity,
    hostname,
    account,
    api,
    lastSessionError,
    clearSessionError,
    setAccountSession,
    connectToRemote,
  } = useShareDesk();

  const [authMode, setAuthMode] = useState<'login' | 'register'>('login');
  const [email, setEmail] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [password, setPassword] = useState('');
  const [authLoading, setAuthLoading] = useState(false);
  const [authError, setAuthError] = useState<string | null>(null);

  const [devices, setDevices] = useState<DeviceRecord[]>([]);
  const [loadingDevices, setLoadingDevices] = useState(false);
  const [binding, setBinding] = useState(false);
  const [aliasInput, setAliasInput] = useState(hostname);
  const [listError, setListError] = useState<string | null>(null);

  // Connect password modal for a selected device
  const [selectedDevice, setSelectedDevice] = useState<DeviceRecord | null>(null);
  const [remotePassword, setRemotePassword] = useState('');
  const [connectingDevice, setConnectingDevice] = useState(false);
  const [connectModalError, setConnectModalError] = useState<string | null>(null);

  const fetchDevices = useCallback(async () => {
    if (!account) return;
    setLoadingDevices(true);
    setListError(null);
    try {
      const list = await api.listDevices(account.token);
      setDevices(list);
    } catch (err) {
      setListError(
        err instanceof Error ? err.message : 'No se pudo obtener la libreta.',
      );
    } finally {
      setLoadingDevices(false);
    }
  }, [account, api]);

  useEffect(() => {
    if (account) {
      void fetchDevices();
    } else {
      setDevices([]);
    }
  }, [account, fetchDevices]);

  const handleAuthSubmit = async () => {
    setAuthError(null);
    const trimmedEmail = email.trim().toLowerCase();
    if (!trimmedEmail.includes('@') || password.length < 6) {
      setAuthError('Ingresá un email válido y una contraseña de al menos 6 caracteres.');
      return;
    }
    if (authMode === 'register' && !displayName.trim()) {
      setAuthError('Ingresá tu nombre visible.');
      return;
    }

    setAuthLoading(true);
    try {
      const res =
        authMode === 'login'
          ? await api.login({ email: trimmedEmail, password })
          : await api.register({
              email: trimmedEmail,
              display_name: displayName.trim(),
              password,
            });
      await setAccountSession({ token: res.token, profile: res.profile });
      setPassword('');
    } catch (err) {
      setAuthError(
        err instanceof Error ? err.message : 'Error de autenticación.',
      );
    } finally {
      setAuthLoading(false);
    }
  };

  const handleBindThisDevice = async () => {
    if (!account || !identity) return;
    setBinding(true);
    setListError(null);
    try {
      await api.bindDevice(account.token, {
        device_id: identity.deviceId,
        public_key_b64: identity.publicKeyB64,
        alias: aliasInput.trim() || hostname,
        os: 'Other',
      });
      await fetchDevices();
    } catch (err) {
      setListError(
        err instanceof Error
          ? err.message
          : 'No se pudo vincular este dispositivo.',
      );
    } finally {
      setBinding(false);
    }
  };

  const handleUnbindDevice = (device: DeviceRecord) => {
    if (!account) return;
    Alert.alert(
      'Desvincular equipo',
      `¿Quitar "${device.alias}" (${formatDeviceId(device.device_id)}) de tu libreta?`,
      [
        { text: 'Cancelar', style: 'cancel' },
        {
          text: 'Desvincular',
          style: 'destructive',
          onPress: async () => {
            try {
              await api.unbindDevice(account.token, device.device_id);
              await fetchDevices();
            } catch (err) {
              setListError(
                err instanceof Error ? err.message : 'Error al desvincular.',
              );
            }
          },
        },
      ],
    );
  };

  const handleConfirmConnect = async () => {
    if (!selectedDevice) return;
    if (!remotePassword.trim()) {
      setConnectModalError('Ingresá la contraseña del equipo remoto.');
      return;
    }
    setConnectModalError(null);
    setConnectingDevice(true);
    try {
      await connectToRemote({
        targetId: selectedDevice.device_id,
        password: remotePassword.trim(),
        alias: selectedDevice.alias,
      });
      setSelectedDevice(null);
      setRemotePassword('');
    } catch (err) {
      setConnectModalError(
        err instanceof Error ? err.message : 'Error al conectar.',
      );
    } finally {
      setConnectingDevice(false);
    }
  };

  if (!account) {
    return (
      <ScrollView
        style={styles.container}
        contentContainerStyle={styles.content}
        keyboardShouldPersistTaps="handled"
      >
        <Text style={styles.pageTitle}>Libreta de Equipos</Text>
        <Text style={styles.pageSubtitle}>
          Iniciá sesión para sincronizar tus equipos vinculados y ver cuáles están en línea en tiempo real.
        </Text>

        <View style={styles.card}>
          <View style={styles.segmentRow}>
            <Pressable
              onPress={() => {
                setAuthMode('login');
                setAuthError(null);
              }}
              style={[
                styles.segmentBtn,
                authMode === 'login' && styles.segmentBtnActive,
              ]}
            >
              <Text
                style={[
                  styles.segmentText,
                  authMode === 'login' && styles.segmentTextActive,
                ]}
              >
                Iniciar sesión
              </Text>
            </Pressable>
            <Pressable
              onPress={() => {
                setAuthMode('register');
                setAuthError(null);
              }}
              style={[
                styles.segmentBtn,
                authMode === 'register' && styles.segmentBtnActive,
              ]}
            >
              <Text
                style={[
                  styles.segmentText,
                  authMode === 'register' && styles.segmentTextActive,
                ]}
              >
                Crear cuenta
              </Text>
            </Pressable>
          </View>

          {authMode === 'register' && (
            <>
              <Text style={styles.inputLabel}>Nombre visible</Text>
              <TextInput
                style={styles.input}
                value={displayName}
                onChangeText={setDisplayName}
                placeholder="Ej. Hernán"
                placeholderTextColor={COLORS.textMuted}
              />
            </>
          )}

          <Text style={[styles.inputLabel, { marginTop: 12 }]}>Email</Text>
          <TextInput
            style={styles.input}
            value={email}
            onChangeText={setEmail}
            placeholder="usuario@dominio.com"
            placeholderTextColor={COLORS.textMuted}
            keyboardType="email-address"
            autoCapitalize="none"
            autoCorrect={false}
          />

          <Text style={[styles.inputLabel, { marginTop: 12 }]}>Contraseña</Text>
          <TextInput
            style={styles.input}
            value={password}
            onChangeText={setPassword}
            placeholder="Mínimo 6 caracteres"
            placeholderTextColor={COLORS.textMuted}
            secureTextEntry
            autoCapitalize="none"
          />

          {authError && (
            <View style={styles.errorBox}>
              <Ionicons name="alert-circle" size={16} color={COLORS.danger} />
              <Text style={styles.errorText}>{authError}</Text>
            </View>
          )}

          <Pressable
            onPress={() => void handleAuthSubmit()}
            disabled={authLoading}
            style={({ pressed }) => [
              styles.primaryBtn,
              authLoading && { opacity: 0.5 },
              pressed && styles.pressed,
            ]}
          >
            {authLoading ? (
              <ActivityIndicator color={COLORS.bg} />
            ) : (
              <Text style={styles.primaryBtnText}>
                {authMode === 'login' ? 'Entrar' : 'Registrarme'}
              </Text>
            )}
          </Pressable>
        </View>
      </ScrollView>
    );
  }

  const thisDeviceBound =
    identity && devices.some((d) => d.device_id === identity.deviceId);

  return (
    <View style={styles.container}>
      <ScrollView
        contentContainerStyle={styles.content}
        refreshControl={
          <RefreshControl
            refreshing={loadingDevices}
            onRefresh={() => void fetchDevices()}
            tintColor={COLORS.primary}
          />
        }
      >
        {/* Profile Header */}
        <View style={styles.profileCard}>
          <View style={styles.avatar}>
            <Text style={styles.avatarText}>
              {account.profile.display_name.slice(0, 1).toUpperCase()}
            </Text>
          </View>
          <View style={{ flex: 1 }}>
            <Text style={styles.profileName}>{account.profile.display_name}</Text>
            <Text style={styles.profileEmail}>{account.profile.email}</Text>
          </View>
          <Pressable
            onPress={() => void setAccountSession(null)}
            style={styles.logoutBtn}
          >
            <Ionicons name="log-out-outline" size={20} color={COLORS.danger} />
          </Pressable>
        </View>

        {/* Bind Current Device */}
        {!thisDeviceBound && identity && (
          <View style={styles.card}>
            <Text style={styles.cardTitle}>Vincular este teléfono</Text>
            <Text style={styles.cardSub}>
              Asociá tu ID ({formatDeviceId(identity.deviceId)}) a tu cuenta.
            </Text>
            <View style={styles.bindRow}>
              <TextInput
                style={[styles.input, { flex: 1 }]}
                value={aliasInput}
                onChangeText={setAliasInput}
                placeholder="Alias del dispositivo"
                placeholderTextColor={COLORS.textMuted}
              />
              <Pressable
                onPress={() => void handleBindThisDevice()}
                disabled={binding}
                style={({ pressed }) => [
                  styles.bindBtn,
                  pressed && styles.pressed,
                ]}
              >
                {binding ? (
                  <ActivityIndicator size="small" color={COLORS.bg} />
                ) : (
                  <Text style={styles.bindBtnText}>Vincular</Text>
                )}
              </Pressable>
            </View>
          </View>
        )}

        {lastSessionError && (
          <Pressable onPress={clearSessionError} style={styles.errorBox}>
            <Ionicons name="alert-circle" size={16} color={COLORS.danger} />
            <Text style={styles.errorText}>{lastSessionError}</Text>
            <Ionicons name="close" size={16} color="#FCA5A5" />
          </Pressable>
        )}

        {listError && (
          <View style={styles.errorBox}>
            <Ionicons name="alert-circle" size={16} color={COLORS.danger} />
            <Text style={styles.errorText}>{listError}</Text>
          </View>
        )}

        {/* Devices List */}
        <View style={styles.listHeader}>
          <Text style={styles.sectionHeading}>
            Equipos vinculados ({devices.length})
          </Text>
          <Pressable onPress={() => void fetchDevices()}>
            <Ionicons name="refresh" size={18} color={COLORS.primary} />
          </Pressable>
        </View>

        {devices.length === 0 && !loadingDevices ? (
          <View style={styles.emptyCard}>
            <Ionicons name="desktop-outline" size={32} color={COLORS.textMuted} />
            <Text style={styles.emptyText}>
              Todavía no tenés equipos vinculados. Vinculá tus Hosts de escritorio desde la app de Linux/Windows con esta misma cuenta.
            </Text>
          </View>
        ) : (
          devices.map((dev) => {
            const isSelf = identity?.deviceId === dev.device_id;
            return (
              <Pressable
                key={dev.device_id}
                onPress={() => {
                  if (isSelf) return;
                  setSelectedDevice(dev);
                  setRemotePassword('');
                  setConnectModalError(null);
                }}
                onLongPress={() => handleUnbindDevice(dev)}
                style={({ pressed }) => [
                  styles.deviceCard,
                  pressed && !isSelf && styles.pressed,
                ]}
              >
                <View style={styles.deviceIconBox}>
                  <Ionicons
                    name={osIconName(dev.os)}
                    size={20}
                    color={dev.online ? COLORS.primary : COLORS.textMuted}
                  />
                </View>
                <View style={{ flex: 1 }}>
                  <View style={styles.deviceTopRow}>
                    <Text style={styles.deviceAlias} numberOfLines={1}>
                      {dev.alias}
                      {isSelf ? ' (este equipo)' : ''}
                    </Text>
                    <View
                      style={[
                        styles.onlineBadge,
                        {
                          backgroundColor: dev.online
                            ? COLORS.successMuted
                            : COLORS.surfaceElevated,
                        },
                      ]}
                    >
                      <View
                        style={[
                          styles.statusDot,
                          {
                            backgroundColor: dev.online
                              ? COLORS.success
                              : COLORS.textMuted,
                          },
                        ]}
                      />
                      <Text
                        style={[
                          styles.onlineBadgeText,
                          {
                            color: dev.online
                              ? COLORS.success
                              : COLORS.textSecondary,
                          },
                        ]}
                      >
                        {dev.online ? 'Online' : 'Offline'}
                      </Text>
                    </View>
                  </View>
                  <Text style={styles.deviceIdText}>
                    {formatDeviceId(dev.device_id)} · {dev.os}
                  </Text>
                  <Text style={styles.deviceMeta}>
                    Última vez: {formatLastSeen(dev.last_seen)}
                  </Text>
                </View>
              </Pressable>
            );
          })
        )}
      </ScrollView>

      {/* Connect Password Modal */}
      <Modal
        visible={selectedDevice !== null}
        transparent
        animationType="fade"
        onRequestClose={() => setSelectedDevice(null)}
      >
        <View style={styles.modalBackdrop}>
          <View style={styles.modalCard}>
            <Text style={styles.modalTitle}>
              Conectar a {selectedDevice?.alias}
            </Text>
            <Text style={styles.modalSub}>
              ID: {selectedDevice ? formatDeviceId(selectedDevice.device_id) : ''}
            </Text>

            <TextInput
              style={[styles.input, { marginTop: 14 }]}
              value={remotePassword}
              onChangeText={setRemotePassword}
              placeholder="Contraseña de acceso del Host"
              placeholderTextColor={COLORS.textMuted}
              secureTextEntry
              autoFocus
              returnKeyType="go"
              onSubmitEditing={() => void handleConfirmConnect()}
            />

            {connectModalError && (
              <Text style={styles.modalError}>{connectModalError}</Text>
            )}

            <View style={styles.modalActions}>
              <Pressable
                onPress={() => setSelectedDevice(null)}
                style={styles.modalCancelBtn}
              >
                <Text style={styles.modalCancelText}>Cancelar</Text>
              </Pressable>
              <Pressable
                onPress={() => void handleConfirmConnect()}
                disabled={connectingDevice}
                style={styles.modalConfirmBtn}
              >
                {connectingDevice ? (
                  <ActivityIndicator size="small" color={COLORS.bg} />
                ) : (
                  <Text style={styles.modalConfirmText}>Conectar</Text>
                )}
              </Pressable>
            </View>
          </View>
        </View>
      </Modal>
    </View>
  );
};

const styles = StyleSheet.create({
  container: { flex: 1, backgroundColor: COLORS.bg },
  content: { padding: 16, paddingBottom: 32, gap: 12 },
  pageTitle: { color: COLORS.text, fontSize: 22, fontWeight: '800' },
  pageSubtitle: { color: COLORS.textSecondary, fontSize: 14, lineHeight: 20 },
  card: {
    backgroundColor: COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 16,
  },
  cardTitle: { color: COLORS.text, fontSize: 16, fontWeight: '700' },
  cardSub: { color: COLORS.textSecondary, fontSize: 13, marginTop: 4 },
  segmentRow: {
    flexDirection: 'row',
    backgroundColor: COLORS.bg,
    borderRadius: 12,
    padding: 4,
    marginBottom: 16,
  },
  segmentBtn: {
    flex: 1,
    paddingVertical: 9,
    borderRadius: 9,
    alignItems: 'center',
  },
  segmentBtnActive: { backgroundColor: COLORS.surfaceElevated },
  segmentText: { color: COLORS.textSecondary, fontSize: 14, fontWeight: '600' },
  segmentTextActive: { color: COLORS.text },
  inputLabel: {
    color: COLORS.textSecondary,
    fontSize: 13,
    fontWeight: '600',
    marginBottom: 6,
  },
  input: {
    backgroundColor: COLORS.bg,
    borderWidth: 1,
    borderColor: COLORS.border,
    borderRadius: 12,
    paddingHorizontal: 14,
    paddingVertical: 11,
    color: COLORS.text,
    fontSize: 15,
  },
  primaryBtn: {
    backgroundColor: COLORS.primary,
    borderRadius: 12,
    paddingVertical: 13,
    alignItems: 'center',
    marginTop: 16,
  },
  primaryBtnText: { color: COLORS.bg, fontSize: 15, fontWeight: '800' },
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
  profileCard: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    backgroundColor: COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 14,
  },
  avatar: {
    width: 44,
    height: 44,
    borderRadius: 22,
    backgroundColor: COLORS.primaryMuted,
    alignItems: 'center',
    justifyContent: 'center',
  },
  avatarText: { color: COLORS.primary, fontSize: 18, fontWeight: '800' },
  profileName: { color: COLORS.text, fontSize: 16, fontWeight: '700' },
  profileEmail: { color: COLORS.textSecondary, fontSize: 13 },
  logoutBtn: {
    width: 40,
    height: 40,
    borderRadius: 10,
    backgroundColor: COLORS.dangerMuted,
    alignItems: 'center',
    justifyContent: 'center',
  },
  bindRow: { flexDirection: 'row', gap: 8, marginTop: 10 },
  bindBtn: {
    backgroundColor: COLORS.primary,
    borderRadius: 12,
    paddingHorizontal: 16,
    justifyContent: 'center',
    alignItems: 'center',
  },
  bindBtnText: { color: COLORS.bg, fontSize: 14, fontWeight: '700' },
  listHeader: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    marginTop: 4,
  },
  sectionHeading: { color: COLORS.text, fontSize: 16, fontWeight: '700' },
  emptyCard: {
    backgroundColor: COLORS.surface,
    borderRadius: 16,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 24,
    alignItems: 'center',
    gap: 10,
  },
  emptyText: {
    color: COLORS.textSecondary,
    fontSize: 14,
    textAlign: 'center',
    lineHeight: 20,
  },
  deviceCard: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 12,
    backgroundColor: COLORS.surface,
    borderRadius: 14,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 14,
  },
  deviceIconBox: {
    width: 42,
    height: 42,
    borderRadius: 12,
    backgroundColor: COLORS.surfaceElevated,
    alignItems: 'center',
    justifyContent: 'center',
  },
  deviceTopRow: {
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: 8,
  },
  deviceAlias: { color: COLORS.text, fontSize: 15, fontWeight: '700', flex: 1 },
  onlineBadge: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 5,
    paddingHorizontal: 8,
    paddingVertical: 3,
    borderRadius: 999,
  },
  statusDot: { width: 7, height: 7, borderRadius: 4 },
  onlineBadgeText: { fontSize: 11, fontWeight: '700' },
  deviceIdText: {
    color: COLORS.primary,
    fontSize: 13,
    fontWeight: '600',
    marginTop: 2,
    fontVariant: ['tabular-nums'],
  },
  deviceMeta: { color: COLORS.textMuted, fontSize: 11, marginTop: 2 },
  modalBackdrop: {
    flex: 1,
    backgroundColor: 'rgba(0,0,0,0.72)',
    justifyContent: 'center',
    padding: 20,
  },
  modalCard: {
    backgroundColor: COLORS.surface,
    borderRadius: 18,
    borderWidth: 1,
    borderColor: COLORS.border,
    padding: 20,
  },
  modalTitle: { color: COLORS.text, fontSize: 18, fontWeight: '700' },
  modalSub: { color: COLORS.textSecondary, fontSize: 13, marginTop: 4 },
  modalError: { color: '#FCA5A5', fontSize: 13, marginTop: 8 },
  modalActions: {
    flexDirection: 'row',
    justifyContent: 'flex-end',
    gap: 10,
    marginTop: 18,
  },
  modalCancelBtn: {
    paddingHorizontal: 16,
    paddingVertical: 10,
    borderRadius: 10,
    backgroundColor: COLORS.surfaceElevated,
  },
  modalCancelText: { color: COLORS.textSecondary, fontWeight: '600' },
  modalConfirmBtn: {
    paddingHorizontal: 18,
    paddingVertical: 10,
    borderRadius: 10,
    backgroundColor: COLORS.primary,
    minWidth: 96,
    alignItems: 'center',
  },
  modalConfirmText: { color: COLORS.bg, fontWeight: '800' },
  pressed: { opacity: 0.72 },
});

