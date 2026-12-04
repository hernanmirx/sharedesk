import {
  AuthTokenResponse,
  BindDeviceRequest,
  DEFAULT_SERVER_URL,
  DeviceLookupResponse,
  DeviceRecord,
  HealthResponse,
  LoginRequest,
  RegisterAccountRequest,
} from '../protocol/types';

export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
  }
}

export function normalizeServerUrl(url: string): string {
  const trimmed = url.trim() || DEFAULT_SERVER_URL;
  return trimmed.replace(/\/+$/, '');
}

export function serverUrlToWsUrl(serverUrl: string): string {
  const normalized = normalizeServerUrl(serverUrl);
  if (normalized.startsWith('https://')) {
    return `wss://${normalized.slice('https://'.length)}/ws`;
  }
  if (normalized.startsWith('http://')) {
    return `ws://${normalized.slice('http://'.length)}/ws`;
  }
  if (normalized.startsWith('wss://') || normalized.startsWith('ws://')) {
    return normalized.endsWith('/ws') ? normalized : `${normalized}/ws`;
  }
  return `wss://${normalized}/ws`;
}

export class ShareDeskApiClient {
  private baseUrl: string;

  constructor(serverUrl: string = DEFAULT_SERVER_URL) {
    this.baseUrl = normalizeServerUrl(serverUrl);
  }

  setServerUrl(serverUrl: string): void {
    this.baseUrl = normalizeServerUrl(serverUrl);
  }

  getServerUrl(): string {
    return this.baseUrl;
  }

  private async request<T>(
    path: string,
    options: {
      method?: 'GET' | 'POST' | 'DELETE';
      token?: string;
      body?: unknown;
      timeoutMs?: number;
    } = {},
  ): Promise<T> {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), options.timeoutMs ?? 12_000);

    try {
      const headers: Record<string, string> = {
        Accept: 'application/json',
      };
      if (options.body !== undefined) {
        headers['Content-Type'] = 'application/json';
      }
      if (options.token) {
        headers.Authorization = `Bearer ${options.token}`;
      }

      const res = await fetch(`${this.baseUrl}${path}`, {
        method: options.method ?? 'GET',
        headers,
        body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
        signal: controller.signal,
      });

      if (res.status === 204) {
        return undefined as T;
      }

      const text = await res.text();
      let parsed: unknown = null;
      if (text) {
        try {
          parsed = JSON.parse(text);
        } catch {
          parsed = null;
        }
      }

      if (!res.ok) {
        let msg = text || `HTTP ${res.status}`;
        if (
          parsed &&
          typeof parsed === 'object' &&
          'error' in parsed &&
          typeof (parsed as { error: unknown }).error === 'string'
        ) {
          msg = (parsed as { error: string }).error;
        }
        throw new ApiError(res.status, msg);
      }

      return parsed as T;
    } catch (err) {
      if (err instanceof ApiError) throw err;
      if (err instanceof Error && err.name === 'AbortError') {
        throw new ApiError(0, 'Tiempo de espera agotado al conectar con el servidor');
      }
      throw new ApiError(
        0,
        err instanceof Error ? err.message : 'Error de red desconocido',
      );
    } finally {
      clearTimeout(timeout);
    }
  }

  checkHealth(): Promise<HealthResponse> {
    return this.request<HealthResponse>('/health', { timeoutMs: 8_000 });
  }

  register(req: RegisterAccountRequest): Promise<AuthTokenResponse> {
    return this.request<AuthTokenResponse>('/api/v1/auth/register', {
      method: 'POST',
      body: req,
    });
  }

  login(req: LoginRequest): Promise<AuthTokenResponse> {
    return this.request<AuthTokenResponse>('/api/v1/auth/login', {
      method: 'POST',
      body: req,
    });
  }

  listDevices(token: string): Promise<DeviceRecord[]> {
    return this.request<DeviceRecord[]>('/api/v1/devices', {
      method: 'GET',
      token,
    });
  }

  bindDevice(token: string, req: BindDeviceRequest): Promise<void> {
    return this.request<void>('/api/v1/devices/bind', {
      method: 'POST',
      token,
      body: req,
    });
  }

  unbindDevice(token: string, deviceId: number): Promise<void> {
    return this.request<void>(`/api/v1/devices/${deviceId}`, {
      method: 'DELETE',
      token,
    });
  }

  getDeviceStatus(deviceId: number): Promise<DeviceLookupResponse> {
    return this.request<DeviceLookupResponse>(`/api/v1/devices/${deviceId}/status`, {
      method: 'GET',
    });
  }
}

