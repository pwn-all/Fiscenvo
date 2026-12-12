-- Time and attendance (docs/ATTENDANCE.md): work schedules and calendar exceptions, clocking, leave and
-- monthly timesheets. Every time, date range, leave type and figure is sealed with the company key (`data`);
-- plaintext are only ids, the employee, the UAE date a shift starts and whether it is still open or has an
-- edit request waiting, a leave request's status and a timesheet's month. All new tables start empty and the
-- new employees column is NULL, so existing data is untouched.

-- The member who clocks in as this employee (any role; an `employee` member reaches only their own time).
ALTER TABLE employees ADD COLUMN user_id UUID REFERENCES users(id) ON DELETE SET NULL;
CREATE UNIQUE INDEX employees_user_idx ON employees (company_id, user_id) WHERE user_id IS NOT NULL;

-- Policy, schedules, calendar exceptions and each employee's schedule, in one sealed document.
CREATE TABLE attendance_settings (
    company_id  UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    data        BYTEA NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One row per shift: clock-in to clock-out with its breaks, an edit request and the correction history.
CREATE TABLE attendance_shifts (
    id           UUID PRIMARY KEY,
    company_id   UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    employee_id  UUID NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
    day          DATE NOT NULL,
    open         BOOLEAN NOT NULL DEFAULT false,
    pending      BOOLEAN NOT NULL DEFAULT false,
    data         BYTEA NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX attendance_shifts_day_idx ON attendance_shifts (company_id, employee_id, day);
CREATE UNIQUE INDEX attendance_shifts_one_open ON attendance_shifts (employee_id) WHERE open;

CREATE TABLE leave_requests (
    id           UUID PRIMARY KEY,
    company_id   UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    employee_id  UUID NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
    status       TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'cancelled')),
    data         BYTEA NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX leave_requests_employee_idx ON leave_requests (company_id, employee_id);

-- A month's timesheet as a manager approved it: the figures payroll suggests pay from.
CREATE TABLE attendance_timesheets (
    id           UUID PRIMARY KEY,
    company_id   UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    employee_id  UUID NOT NULL REFERENCES employees(id) ON DELETE CASCADE,
    month        DATE NOT NULL,
    data         BYTEA NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (company_id, employee_id, month)
);
