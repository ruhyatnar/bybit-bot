#!/usr/bin/env bash
# Cadangan harian PostgreSQL + folder state/ tanpa menyertakan .env (2B.3).
# Menyimpan 14 arsip terbaru di BACKUP_DIR (bawaan: ./backups).
set -euo pipefail
umask 077

REPO_DIR="${REPO_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
BACKUP_DIR="${BACKUP_DIR:-${REPO_DIR}/backups}"
KEEP="${KEEP:-14}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
DB_FILE="${BACKUP_DIR}/bot-${STAMP}.sql.gz"
STATE_FILE="${BACKUP_DIR}/state-${STAMP}.tar.gz"

mkdir -p "${BACKUP_DIR}"
cd "${REPO_DIR}"

docker compose exec -T postgres pg_dump -U bot -d bot | gzip -9 > "${DB_FILE}"

if [ -d state ]; then
  tar --exclude='.env' --exclude='*.env' -czf "${STATE_FILE}" state
else
  echo "peringatan: direktori state/ belum ada; hanya cadangan DB yang dibuat" >&2
fi

# Pertahankan KEEP arsip terbaru per jenis (pakai `|| true` agar tidak gagal bila belum ada arsip state).
{ ls -1t "${BACKUP_DIR}"/bot-*.sql.gz 2>/dev/null || true; } | tail -n +$((KEEP + 1)) | xargs -r rm -f
{ ls -1t "${BACKUP_DIR}"/state-*.tar.gz 2>/dev/null || true; } | tail -n +$((KEEP + 1)) | xargs -r rm -f

echo "cadangan selesai: ${DB_FILE} (retensi ${KEEP})"
