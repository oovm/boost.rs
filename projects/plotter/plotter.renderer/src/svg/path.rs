//! SVG `d` attribute serialization for the abstract path model.
//!
//! The path vocabulary itself lives in `plotter-types` as a format-neutral
//! primitive; this module only encodes it into SVG markup.

use plotter_types::{PathCommand, PathData, Point};

use super::format::number;

/// Serialize the commands as an SVG path `d` attribute value.
pub fn path_d(path: &PathData) -> String {
    let mut data = String::new();
    for (index, command) in path.commands.iter().enumerate() {
        if index > 0 {
            data.push(' ');
        }
        match *command {
            PathCommand::MoveTo(point) => {
                data.push('M');
                push_command_point(&mut data, point);
            }
            PathCommand::LineTo(point) => {
                data.push('L');
                push_command_point(&mut data, point);
            }
            PathCommand::QuadraticTo { control, to } => {
                data.push('Q');
                push_command_point(&mut data, control);
                data.push(' ');
                push_command_point(&mut data, to);
            }
            PathCommand::CubicTo { control1, control2, to } => {
                data.push('C');
                push_command_point(&mut data, control1);
                data.push(' ');
                push_command_point(&mut data, control2);
                data.push(' ');
                push_command_point(&mut data, to);
            }
            PathCommand::Close => data.push('Z'),
        }
    }
    data
}

fn push_command_point(data: &mut String, point: Point) {
    data.push_str(&number(point.x));
    data.push(' ');
    data.push_str(&number(point.y));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d_serializes_absolute_commands() {
        let path = PathData::new()
            .move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 2.5))
            .quadratic_to(Point::new(12.0, 3.0), Point::new(14.0, 0.0))
            .cubic_to(Point::new(1.5, 2.5), Point::new(3.5, 4.5), Point::new(5.0, 0.0))
            .close();
        assert_eq!(path_d(&path), "M0 0 L10 2.5 Q12 3 14 0 C1.5 2.5 3.5 4.5 5 0 Z");
    }
}
